//! `tbx archive` — safely inspect, verify, extract, and create zip/tar archives.
//!
//! Extraction is deliberately conservative: every entry is validated before
//! anything is written, special files (symlinks, hard links, devices, FIFOs)
//! are refused, paths must stay inside the output directory, and entry count,
//! depth, size, total size, and compression-ratio limits are enforced.

use crate::util;
use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use tbx_core::{json_ok, Context as TbxContext, Tool};
use walkdir::WalkDir;

const DEFAULT_MAX_ENTRIES: usize = 10_000;
const DEFAULT_MAX_DEPTH: usize = 64;
const DEFAULT_MAX_SIZE: &str = "1G";
const DEFAULT_MAX_TOTAL_SIZE: &str = "4G";
const RATIO_FACTOR: u64 = 100;
const RATIO_SLACK: u64 = 10 * 1024 * 1024;
const MANIFEST_CAP: u64 = 16 * 1024 * 1024;
const AGE_MAGIC: &[u8] = b"age-encryption.org/v1";

// ---------------------------------------------------------------------------
// Command-line interface
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug)]
pub enum ArchiveCmd {
    /// Safely extract a zip or tar archive
    #[command(
        long_about = "Safely extract a zip or tar archive.\n\n\
        Examples:\n  \
        tbx archive extract backup.zip -o restore/              # preview only\n  \
        tbx archive extract backup.zip -o restore/ --apply      # extract\n  \
        tbx archive extract backup.tar.zst -o restore/ --apply --strip-components 1\n  \
        tbx archive extract secrets.tar.gz.age -o out/ --identity key.txt --apply\n\n\
        Every entry is validated before anything is written. Absolute paths, \
        '..', Windows drive prefixes, control characters, symlinks, hard links, \
        special files, encrypted zip entries, duplicate paths, file/dir \
        collisions, and existing destinations (without --overwrite) are \
        refused. Entry count, depth, per-entry size, total size, and the \
        compression ratio are limited. If any violation is found, nothing is \
        extracted and the command fails. Without --apply the plan is printed \
        and no files are written.\n\
        --json emits one JSON object per entry followed by a summary.",
        after_help = "Exit status is non-zero if the archive is refused or extraction fails."
    )]
    Extract(ArchiveExtractArgs),
    /// Create a zip or tar archive
    #[command(
        long_about = "Create a zip or tar archive from files and directories.\n\n\
        Examples:\n  \
        tbx archive create -o backup.zip project/               # preview\n  \
        tbx archive create -o backup.zip project/ --apply\n  \
        tbx archive create -o backup.tar.zst src Cargo.toml --apply\n  \
        tbx archive create -o backup.tar.gz.age --encrypt-recipient age1... --apply\n\n\
        Entries are stored in sorted order. Paths are stored relative to the \
        current directory when the input is below it, otherwise under the \
        input's own name. Symlinks and special files are skipped with a \
        warning. Without --apply the plan is printed and nothing is written.\n\
        --json emits one JSON object per entry followed by a summary."
    )]
    Create(ArchiveCreateArgs),
    /// List archive entries without extracting
    #[command(long_about = "List archive entries without extracting.\n\n\
        Examples:\n  \
        tbx archive list backup.zip\n  \
        tbx --json archive list backup.tar.zst\n\n\
        Entries that would be refused by extraction are still listed but \
        marked unsafe with a reason. Archive order is preserved.")]
    List(ArchiveListArgs),
    /// Verify archive integrity and safety without extracting
    #[command(
        long_about = "Verify archive integrity and safety without extracting.\n\n\
        Examples:\n  \
        tbx archive verify backup.zip\n  \
        tbx archive verify backup.tar.gz --checksums\n  \
        tbx --json archive verify backup.tar.zst\n\n\
        Every entry is read in full and hashed with BLAKE3. CRC errors, \
        truncation, unsafe paths, special entries, collisions, and limit \
        violations are reported per entry. With --checksums an embedded \
        root-level CHECKSUMS (BLAKE3 hex) or checksums.json manifest is \
        compared against the archive contents; unsafe manifest paths and \
        missing listed files are failures. A malformed entry or unsafe path \
        marks the whole verification as failed.\n\
        --json emits one JSON object per entry followed by a summary."
    )]
    Verify(ArchiveVerifyArgs),
}

#[derive(Args, Debug, Clone)]
pub struct ArchiveExtractArgs {
    /// Archive to extract
    pub archive: PathBuf,
    /// Directory to extract into
    #[arg(short, long, value_name = "DIR")]
    pub output: PathBuf,
    /// Remove this many leading path components
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub strip_components: usize,
    /// Replace existing regular files
    #[arg(long)]
    pub overwrite: bool,
    /// Actually write files (without this flag, only show the plan)
    #[arg(long)]
    pub apply: bool,
    /// Re-read each extracted file and verify its size and BLAKE3 hash
    #[arg(long)]
    pub verify: bool,
    /// Maximum number of entries to scan (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_ENTRIES, value_name = "N")]
    pub max_entries: usize,
    /// Maximum uncompressed size of one entry (0 = unlimited)
    #[arg(long, default_value = DEFAULT_MAX_SIZE, value_name = "SIZE")]
    pub max_size: String,
    /// Maximum total uncompressed size (0 = unlimited)
    #[arg(long, default_value = DEFAULT_MAX_TOTAL_SIZE, value_name = "SIZE")]
    pub max_total_size: String,
    /// Maximum path depth in components (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_DEPTH, value_name = "N")]
    pub max_depth: usize,
    /// age identity file used to decrypt a .age archive
    #[arg(long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
pub struct ArchiveCreateArgs {
    /// Files or directories to archive
    #[arg(required = true, value_name = "PATH")]
    pub paths: Vec<PathBuf>,
    /// Output archive path
    #[arg(short, long, value_name = "PATH")]
    pub output: PathBuf,
    /// Archive format (inferred from the output extension when omitted)
    #[arg(long, value_enum)]
    pub format: Option<ArchiveFormatArg>,
    /// Exclude entries whose stored path matches this regex (repeatable)
    #[arg(long, value_name = "REGEX")]
    pub exclude: Vec<String>,
    /// Encrypt the archive with age for this recipient (e.g. age1... or ssh-ed25519 ...)
    #[arg(long, value_name = "RECIPIENT")]
    pub encrypt_recipient: Option<String>,
    /// Replace an existing output archive
    #[arg(long)]
    pub overwrite: bool,
    /// Actually write the archive (without this flag, only show the plan)
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args, Debug, Clone)]
pub struct ArchiveListArgs {
    /// Archive to list
    pub archive: PathBuf,
}

#[derive(Args, Debug, Clone)]
pub struct ArchiveVerifyArgs {
    /// Archive to verify
    pub archive: PathBuf,
    /// Compare entries against an embedded CHECKSUMS or checksums.json manifest
    #[arg(long)]
    pub checksums: bool,
    /// Maximum number of entries to scan (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_ENTRIES, value_name = "N")]
    pub max_entries: usize,
    /// Maximum uncompressed size of one entry (0 = unlimited)
    #[arg(long, default_value = DEFAULT_MAX_SIZE, value_name = "SIZE")]
    pub max_size: String,
    /// Maximum total uncompressed size (0 = unlimited)
    #[arg(long, default_value = DEFAULT_MAX_TOTAL_SIZE, value_name = "SIZE")]
    pub max_total_size: String,
    /// Maximum path depth in components (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_DEPTH, value_name = "N")]
    pub max_depth: usize,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormatArg {
    Zip,
    Tar,
    #[value(name = "tar.gz", alias = "tgz", alias = "tar-gz")]
    TarGz,
    #[value(name = "tar.zst", alias = "tzst", alias = "tar-zst")]
    TarZst,
}

impl From<ArchiveFormatArg> for ArchiveFormat {
    fn from(value: ArchiveFormatArg) -> Self {
        match value {
            ArchiveFormatArg::Zip => ArchiveFormat::Zip,
            ArchiveFormatArg::Tar => ArchiveFormat::Tar,
            ArchiveFormatArg::TarGz => ArchiveFormat::TarGz,
            ArchiveFormatArg::TarZst => ArchiveFormat::TarZst,
        }
    }
}

/// Tool entry point for `tbx archive`.
pub struct ArchiveTool {
    pub cmd: ArchiveCmd,
}

impl Tool for ArchiveTool {
    fn name(&self) -> &'static str {
        "archive"
    }

    fn description(&self) -> &'static str {
        "Safely inspect, verify, extract, and create zip and tar archives."
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        match &self.cmd {
            ArchiveCmd::Extract(args) => extract_command(args, ctx),
            ArchiveCmd::Create(args) => create_command(args, ctx),
            ArchiveCmd::List(args) => list_command(args, ctx),
            ArchiveCmd::Verify(args) => verify_command(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarZst,
}

impl ArchiveFormat {
    fn label(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarZst => "tar.zst",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarZst => "tar.zst",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadFormat {
    Zip,
    Tar,
    TarGz,
}

#[derive(Debug, Default, Clone)]
struct Limits {
    max_entries: usize,
    max_size: u64,
    max_total_size: u64,
    max_depth: usize,
}

impl Limits {
    fn new(
        max_entries: usize,
        max_size: &str,
        max_total_size: &str,
        max_depth: usize,
    ) -> Result<Self> {
        Ok(Self {
            max_entries,
            max_size: parse_size(max_size).context("parse --max-size")?,
            max_total_size: parse_size(max_total_size).context("parse --max-total-size")?,
            max_depth,
        })
    }
}

/// Parse a human size such as `10M`, `1G`, or `512KiB` (0 = unlimited).
fn parse_size(input: &str) -> Result<u64> {
    let text = input.trim();
    if text.is_empty() {
        bail!("empty size value");
    }
    let bytes = text.as_bytes();
    let mut split = 0;
    while split < bytes.len() && (bytes[split].is_ascii_digit() || bytes[split] == b'.') {
        split += 1;
    }
    if split == 0 {
        bail!("invalid size '{input}' (expected e.g. 10M, 1G, 512K)");
    }
    let number: f64 = text[..split]
        .parse()
        .with_context(|| format!("invalid size '{input}'"))?;
    if !number.is_finite() || number < 0.0 {
        bail!("invalid size '{input}'");
    }
    let unit = text[split..].trim().to_ascii_lowercase();
    let multiplier: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => bail!("unknown size unit '{unit}' in '{input}' (use K, M, G, or T)"),
    };
    let value = number * multiplier as f64;
    if value > u64::MAX as f64 {
        bail!("size '{input}' is too large");
    }
    Ok(value.round() as u64)
}

fn exceeds_ratio(total: u64, compressed: u64) -> bool {
    total
        > compressed
            .saturating_mul(RATIO_FACTOR)
            .saturating_add(RATIO_SLACK)
}

/// Owned temporary directory (removed on drop).
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        let path = util::temp_dir(prefix);
        fs::create_dir_all(&path)
            .with_context(|| format!("create temporary directory {}", path.display()))?;
        Ok(Self { path })
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Removes a temporary file on drop unless disarmed after a successful rename.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Dir,
    Symlink,
    Hardlink,
    Other,
}

impl EntryKind {
    fn label(self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Dir => "dir",
            EntryKind::Symlink => "symlink",
            EntryKind::Hardlink => "hardlink",
            EntryKind::Other => "other",
        }
    }

    fn refusal_reason(self) -> Option<&'static str> {
        match self {
            EntryKind::File | EntryKind::Dir => None,
            EntryKind::Symlink => Some("symbolic links are not allowed"),
            EntryKind::Hardlink => Some("hard links are not allowed"),
            EntryKind::Other => Some("special files (devices, FIFOs, sockets) are not allowed"),
        }
    }
}

/// Normalize and validate an archive path, treating backslashes as separators.
fn normalize_entry_path(raw: &str) -> std::result::Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err("empty path".to_string());
    }
    if raw.chars().any(|ch| ch.is_control()) {
        return Err("path contains a control character".to_string());
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err("absolute path".to_string());
    }
    if normalized.contains(':') {
        return Err("Windows drive or stream separator ':' in path".to_string());
    }
    let mut components = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("parent directory component '..' in path".to_string());
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Err(format!("path component '{part}' ends with a dot or space"));
        }
        if is_reserved_component(part) {
            return Err(format!("Windows reserved name '{part}' in path"));
        }
        components.push(part.to_string());
    }
    Ok(components)
}

fn is_reserved_component(part: &str) -> bool {
    let base = part.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = base.as_bytes();
    bytes.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

fn validate_stored_component(part: &str) -> std::result::Result<(), String> {
    if part.is_empty() || part == "." || part == ".." {
        return Err("empty or relative path component".to_string());
    }
    if part.contains('\\') {
        return Err("contains a backslash".to_string());
    }
    if part.contains(':') {
        return Err("contains a colon".to_string());
    }
    if part.chars().any(|ch| ch.is_control()) {
        return Err("contains a control character".to_string());
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return Err("ends with a dot or space".to_string());
    }
    if is_reserved_component(part) {
        return Err("uses a reserved Windows file name".to_string());
    }
    Ok(())
}

/// Validate a stored path being created; unlike extraction, backslashes are
/// rejected rather than treated as separators.
fn validate_stored_path(stored: &str, source: &Path) -> Result<Vec<String>> {
    if stored.is_empty() {
        bail!("cannot store an empty path for {}", source.display());
    }
    let mut components = Vec::new();
    for part in stored.split('/') {
        validate_stored_component(part).map_err(|reason| {
            anyhow!(
                "cannot store {} safely: {reason} (component '{}')",
                source.display(),
                part
            )
        })?;
        components.push(part.to_string());
    }
    Ok(components)
}

/// Tracks file/directory collisions, case-insensitively for portability.
#[derive(Default)]
struct CollisionTracker {
    files: HashMap<String, String>,
    dirs_explicit: HashMap<String, String>,
    dirs_all: HashMap<String, String>,
}

impl CollisionTracker {
    fn key(components: &[String], end: usize) -> String {
        components[..end].join("/").to_ascii_lowercase()
    }

    fn add_dir(&mut self, components: &[String]) -> std::result::Result<(), String> {
        if components.is_empty() {
            return Ok(());
        }
        let display = components.join("/");
        for end in 1..=components.len() {
            let key = Self::key(components, end);
            if let Some(file) = self.files.get(&key) {
                return Err(format!(
                    "directory entry \"{display}\" conflicts with file entry \"{file}\""
                ));
            }
        }
        let key = Self::key(components, components.len());
        if let Some(existing) = self.dirs_explicit.get(&key) {
            return Err(format!(
                "duplicate directory entry \"{display}\" (conflicts with \"{existing}\")"
            ));
        }
        self.dirs_explicit.insert(key, display.clone());
        for end in 1..=components.len() {
            let key = Self::key(components, end);
            self.dirs_all
                .entry(key)
                .or_insert_with(|| components[..end].join("/"));
        }
        Ok(())
    }

    fn add_file(&mut self, components: &[String]) -> std::result::Result<(), String> {
        if components.is_empty() {
            return Err("empty file path".to_string());
        }
        let display = components.join("/");
        for end in 1..components.len() {
            let key = Self::key(components, end);
            if let Some(file) = self.files.get(&key) {
                return Err(format!(
                    "file entry \"{display}\" conflicts with file entry \"{file}\" used as a directory"
                ));
            }
        }
        let key = Self::key(components, components.len());
        if let Some(existing) = self.files.get(&key) {
            return Err(format!(
                "duplicate file entry \"{display}\" (conflicts with \"{existing}\")"
            ));
        }
        if let Some(dir) = self.dirs_all.get(&key) {
            return Err(format!(
                "file entry \"{display}\" conflicts with directory \"{dir}\""
            ));
        }
        self.files.insert(key, display.clone());
        for end in 1..components.len() {
            let key = Self::key(components, end);
            self.dirs_all
                .entry(key)
                .or_insert_with(|| components[..end].join("/"));
        }
        Ok(())
    }
}

fn mode_number(mode: Option<u32>) -> Option<u32> {
    mode.map(|value| value & 0o7777)
}

fn mode_octal(mode: Option<u32>) -> Option<String> {
    mode.map(|value| format!("{:04o}", value & 0o7777))
}

fn unix_mode_of(meta: &fs::Metadata, is_dir: bool) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = is_dir;
        meta.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        if is_dir {
            0o755
        } else {
            0o644
        }
    }
}

fn unix_mtime(modified: Option<SystemTime>) -> u64 {
    modified
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn zip_mtime(modified: Option<SystemTime>) -> Option<zip::DateTime> {
    let modified = modified?;
    let local: chrono::DateTime<chrono::Local> = modified.into();
    use chrono::{Datelike, Timelike};
    zip::DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    )
    .ok()
}

fn blake3_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("read {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// A reader that errors if the underlying file is shorter than expected.
struct ExactReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> ExactReader<R> {
    fn new(inner: R, remaining: u64) -> Self {
        Self { inner, remaining }
    }
}

impl<R: Read> Read for ExactReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let max = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if max == 0 {
            return Ok(0);
        }
        let read = self.inner.read(&mut buf[..max])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "file changed while archiving (shorter than expected)",
            ));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}

/// A writer that updates a BLAKE3 hasher with every byte written to it.
struct HashingWriter<'a, W: Write + ?Sized> {
    inner: &'a mut W,
    hasher: &'a mut blake3::Hasher,
}

impl<W: Write + ?Sized> Write for HashingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Copy at most `cap` bytes (None = unlimited), detecting one byte beyond the
/// cap without writing it. Returns `(bytes_written, exceeded_cap)`.
fn copy_capped<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cap: Option<u64>,
) -> io::Result<(u64, bool)> {
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let want = match cap {
            Some(limit) => {
                let remaining = limit.saturating_sub(total);
                if remaining == 0 {
                    let mut probe = [0u8; 1];
                    let read = reader.read(&mut probe)?;
                    if read == 0 {
                        return Ok((total, false));
                    }
                    return Ok((total, true));
                }
                remaining.min(buffer.len() as u64) as usize
            }
            None => buffer.len(),
        };
        let read = reader.read(&mut buffer[..want])?;
        if read == 0 {
            return Ok((total, false));
        }
        writer.write_all(&buffer[..read])?;
        total += read as u64;
    }
}

fn cap_for(limits: &Limits, total_so_far: u64) -> Option<u64> {
    let per_entry = if limits.max_size != 0 {
        Some(limits.max_size)
    } else {
        None
    };
    let total = if limits.max_total_size != 0 {
        Some(limits.max_total_size.saturating_sub(total_so_far))
    } else {
        None
    };
    match (per_entry, total) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn require_tool(name: &str, purpose: &str) -> Result<PathBuf> {
    util::which(name).ok_or_else(|| {
        anyhow!(
            "{name} not found on PATH (needed to {purpose}); install {name} or perform this step manually"
        )
    })
}

fn combine_reasons(reasons: &[String]) -> Option<String> {
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

fn push_reason(reasons: &mut Vec<String>, reason: impl Into<String>) {
    let reason = reason.into();
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

// ---------------------------------------------------------------------------
// Archive detection and preparation
// ---------------------------------------------------------------------------

struct PreparedArchive {
    original: PathBuf,
    format: ReadFormat,
    detected: &'static str,
    path: PathBuf,
    source_size: u64,
    ratio_source: Option<u64>,
    age_encrypted: bool,
    _temp: Option<TempDir>,
}

fn read_prefix(path: &Path, length: usize) -> Result<Vec<u8>> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut buffer = vec![0u8; length];
    let mut filled = 0;
    while filled < length {
        let read = file
            .read(&mut buffer[filled..])
            .with_context(|| format!("read {}", path.display()))?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    buffer.truncate(filled);
    Ok(buffer)
}

fn file_name_without_age(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    if name.len() > 4 && lower.ends_with(".age") {
        name.get(..name.len() - 4).map(str::to_string)
    } else {
        None
    }
}

fn detect_format(prefix: &[u8], extension_hint: &Path) -> Result<ArchiveFormat> {
    if prefix.starts_with(b"PK\x03\x04")
        || prefix.starts_with(b"PK\x05\x06")
        || prefix.starts_with(b"PK\x07\x08")
    {
        return Ok(ArchiveFormat::Zip);
    }
    if prefix.starts_with(&[0x1f, 0x8b]) {
        return Ok(ArchiveFormat::TarGz);
    }
    if prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Ok(ArchiveFormat::TarZst);
    }
    if prefix.len() >= 262 && &prefix[257..262] == b"ustar" {
        return Ok(ArchiveFormat::Tar);
    }
    let name = extension_hint
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let format = if name.ends_with(".tar.gz") || name.ends_with(".tgz") || name.ends_with(".gz") {
        ArchiveFormat::TarGz
    } else if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        ArchiveFormat::TarZst
    } else if name.ends_with(".tar") {
        ArchiveFormat::Tar
    } else if name.ends_with(".zip") {
        ArchiveFormat::Zip
    } else {
        bail!(
            "unsupported archive format for {} (expected zip, tar, tar.gz, or tar.zst; pass a .zip/.tar/.tar.gz/.tar.zst name or use --format when creating)",
            extension_hint.display()
        );
    };
    Ok(format)
}

/// Prepare an archive for reading: optionally decrypt `.age` and decompress
/// `tar.zst` to a temporary tar file.
fn prepare_archive(
    original: &Path,
    identity: Option<&Path>,
    allow_age: bool,
) -> Result<PreparedArchive> {
    let metadata = fs::metadata(original)
        .with_context(|| format!("inspect archive {}", original.display()))?;
    if !metadata.is_file() {
        bail!("{} is not a regular file", original.display());
    }
    let mut source_size = metadata.len();
    let mut temp: Option<TempDir> = None;
    let mut effective = original.to_path_buf();
    let mut age_encrypted = false;
    let mut extension_hint = original.to_path_buf();
    let prefix = read_prefix(original, 512)?;

    if prefix.starts_with(AGE_MAGIC) {
        if !allow_age {
            bail!(
                "{} is age-encrypted; this command does not decrypt .age archives (use `tbx archive extract --identity <FILE>` or decrypt it first)",
                original.display()
            );
        }
        let identity = identity.ok_or_else(|| {
            anyhow!(
                "{} is age-encrypted; pass --identity <FILE> to decrypt it",
                original.display()
            )
        })?;
        let identity_meta = fs::metadata(identity)
            .with_context(|| format!("inspect age identity {}", identity.display()))?;
        if !identity_meta.is_file() {
            bail!("age identity {} is not a regular file", identity.display());
        }
        let age = require_tool("age", "decrypt age archives")?;
        let directory = TempDir::new("archive-age")?;
        let inner_name = file_name_without_age(original).unwrap_or_else(|| "decrypted".to_string());
        let decrypted = directory.join(&inner_name);
        let file = File::create(&decrypted)
            .with_context(|| format!("create temporary file {}", decrypted.display()))?;
        let output = Command::new(&age)
            .arg("-d")
            .arg("-i")
            .arg(identity)
            .arg(original)
            .stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("run age to decrypt {}", original.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "age failed to decrypt {} ({}): {}",
                original.display(),
                output.status,
                stderr.trim()
            );
        }
        let decrypted_meta = fs::metadata(&decrypted)
            .with_context(|| format!("inspect decrypted file {}", decrypted.display()))?;
        source_size = decrypted_meta.len();
        effective = decrypted;
        age_encrypted = true;
        temp = Some(directory);
        extension_hint = PathBuf::from(
            file_name_without_age(original).unwrap_or_else(|| "decrypted".to_string()),
        );
    }

    let format = detect_format(&read_prefix(&effective, 512)?, &extension_hint)?;
    let detected = format.label();
    let ratio_source = match format {
        ArchiveFormat::TarGz | ArchiveFormat::TarZst => Some(source_size),
        ArchiveFormat::Zip | ArchiveFormat::Tar => None,
    };
    let (read_format, effective_path) = match format {
        ArchiveFormat::Zip => (ReadFormat::Zip, effective),
        ArchiveFormat::Tar => (ReadFormat::Tar, effective),
        ArchiveFormat::TarGz => (ReadFormat::TarGz, effective),
        ArchiveFormat::TarZst => {
            let zstd = require_tool("zstd", "decompress tar.zst archives")?;
            if temp.is_none() {
                temp = Some(TempDir::new("archive-zstd")?);
            }
            let directory = temp.as_ref().expect("temporary directory exists");
            let tar_path = directory.join("archive.tar");
            let file = File::create(&tar_path)
                .with_context(|| format!("create temporary tar {}", tar_path.display()))?;
            let output = Command::new(&zstd)
                .arg("-d")
                .arg("-q")
                .arg("-c")
                .arg(&effective)
                .stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::piped())
                .output()
                .with_context(|| format!("run zstd to decompress {}", effective.display()))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!(
                    "zstd failed to decompress {} ({}): {}",
                    effective.display(),
                    output.status,
                    stderr.trim()
                );
            }
            (ReadFormat::Tar, tar_path)
        }
    };

    Ok(PreparedArchive {
        original: original.to_path_buf(),
        format: read_format,
        detected,
        path: effective_path,
        source_size,
        ratio_source,
        age_encrypted,
        _temp: temp,
    })
}

fn open_stream(archive: &PreparedArchive) -> Result<Box<dyn Read>> {
    let file =
        File::open(&archive.path).with_context(|| format!("open {}", archive.path.display()))?;
    match archive.format {
        ReadFormat::Tar => Ok(Box::new(file)),
        ReadFormat::TarGz => Ok(Box::new(GzDecoder::new(file))),
        ReadFormat::Zip => bail!("internal error: zip archives are not streamed"),
    }
}

fn zip_entry_kind(name: &[u8], mode: Option<u32>) -> EntryKind {
    let type_bits = mode.map(|value| value & 0o170000).unwrap_or(0);
    match type_bits {
        0o120000 => EntryKind::Symlink,
        0o040000 => EntryKind::Dir,
        0o100000 => EntryKind::File,
        0 => {
            if name.ends_with(b"/") {
                EntryKind::Dir
            } else {
                EntryKind::File
            }
        }
        _ => EntryKind::Other,
    }
}

fn tar_entry_kind(kind: tar::EntryType) -> EntryKind {
    if kind.is_file() {
        EntryKind::File
    } else if kind.is_dir() {
        EntryKind::Dir
    } else if kind.is_symlink() {
        EntryKind::Symlink
    } else if kind.is_hard_link() {
        EntryKind::Hardlink
    } else {
        EntryKind::Other
    }
}

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ScannedEntry {
    index: usize,
    raw_path: String,
    components: Option<Vec<String>>,
    kind: EntryKind,
    size: u64,
    compressed_size: Option<u64>,
    mode: Option<u32>,
    encrypted: bool,
    violation: Option<String>,
    blake3: Option<String>,
    manifest: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct BaseScan {
    entries: Vec<ScannedEntry>,
    issues: Vec<String>,
    complete: bool,
    total_size: u64,
    ratio_compressed: Option<u64>,
    manifest_issues: Vec<String>,
}

impl BaseScan {
    fn files(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .count()
    }

    fn directories(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Dir)
            .count()
    }
}

fn validate_scanned_path(
    raw_bytes: &[u8],
    kind: EntryKind,
    limits: &Limits,
) -> (String, Option<Vec<String>>, Vec<String>) {
    let raw = String::from_utf8_lossy(raw_bytes).into_owned();
    let mut reasons = Vec::new();
    let components = match std::str::from_utf8(raw_bytes) {
        Ok(text) => match normalize_entry_path(text) {
            Ok(components) => {
                if components.is_empty() && kind != EntryKind::Dir {
                    push_reason(&mut reasons, "empty path");
                }
                if !components.is_empty()
                    && limits.max_depth != 0
                    && components.len() > limits.max_depth
                {
                    push_reason(
                        &mut reasons,
                        format!(
                            "path depth {} exceeds --max-depth {}",
                            components.len(),
                            limits.max_depth
                        ),
                    );
                }
                Some(components)
            }
            Err(reason) => {
                push_reason(&mut reasons, reason);
                None
            }
        },
        Err(_) => {
            push_reason(&mut reasons, "path is not valid UTF-8");
            None
        }
    };
    if let Some(reason) = kind.refusal_reason() {
        push_reason(&mut reasons, reason);
    }
    (raw, components, reasons)
}

fn manifest_name(components: &[String]) -> Option<&'static str> {
    if components.len() != 1 {
        return None;
    }
    match components[0].as_str() {
        "CHECKSUMS" => Some("CHECKSUMS"),
        "checksums.json" => Some("checksums.json"),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct EntryRead {
    bytes: u64,
    error: Option<String>,
}

/// Read an entry fully while hashing and optionally capturing it, enforcing
/// per-entry and remaining-total caps. One byte beyond a cap is probed but not
/// included in the hash or capture.
fn read_entry_data<R: Read>(
    reader: &mut R,
    cap: Option<u64>,
    hasher: &mut blake3::Hasher,
    captured: &mut Option<Vec<u8>>,
) -> EntryRead {
    let mut buffer = [0u8; 64 * 1024];
    let mut result = EntryRead::default();
    loop {
        let want = match cap {
            Some(limit) => {
                let remaining = limit.saturating_sub(result.bytes);
                if remaining == 0 {
                    let mut probe = [0u8; 1];
                    match reader.read(&mut probe) {
                        Ok(0) => return result,
                        Ok(_) => {
                            result.bytes += 1;
                            return result;
                        }
                        Err(error) => {
                            result.error = Some(error.to_string());
                            return result;
                        }
                    }
                }
                remaining.min(buffer.len() as u64) as usize
            }
            None => buffer.len(),
        };
        let read = match reader.read(&mut buffer[..want]) {
            Ok(read) => read,
            Err(error) => {
                result.error = Some(error.to_string());
                return result;
            }
        };
        if read == 0 {
            return result;
        }
        result.bytes += read as u64;
        hasher.update(&buffer[..read]);
        if let Some(data) = captured.as_mut() {
            data.extend_from_slice(&buffer[..read]);
        }
    }
}

/// Scan a zip archive, reading entry data to validate CRCs and sizes.
fn scan_zip(
    archive: &PreparedArchive,
    limits: &Limits,
    capture_manifests: bool,
) -> Result<BaseScan> {
    let file =
        File::open(&archive.path).with_context(|| format!("open {}", archive.path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("open zip archive {}", archive.original.display()))?;
    let mut scan = BaseScan {
        complete: true,
        ..Default::default()
    };

    // The ratio must use the compressed size of the whole archive, not just the
    // entries scanned so far, to avoid false positives.
    let mut compressed_total = 0u64;
    let mut complete_directory = true;
    for index in 0..zip.len() {
        match zip.by_index(index) {
            Ok(entry) => {
                compressed_total = compressed_total.saturating_add(entry.compressed_size())
            }
            Err(_) => {
                complete_directory = false;
                break;
            }
        }
    }
    if !complete_directory {
        compressed_total = archive.source_size;
    }
    scan.ratio_compressed = Some(compressed_total);

    let total = zip.len();
    for index in 0..total {
        if limits.max_entries != 0 && scan.entries.len() >= limits.max_entries {
            scan.issues.push(format!(
                "archive contains more than {} entries (raise --max-entries)",
                limits.max_entries
            ));
            scan.complete = false;
            break;
        }
        let mut entry = match zip.by_index(index) {
            Ok(entry) => entry,
            Err(error) => {
                scan.issues
                    .push(format!("read zip entry #{}: {error}", index + 1));
                scan.complete = false;
                break;
            }
        };
        let raw_bytes = entry.name_raw().to_vec();
        let mode = entry.unix_mode();
        let kind = zip_entry_kind(&raw_bytes, mode);
        let declared_size = entry.size();
        let compressed_size = entry.compressed_size();
        let encrypted = entry.encrypted();
        let (raw, components, mut reasons) = validate_scanned_path(&raw_bytes, kind, limits);
        if encrypted {
            push_reason(&mut reasons, "encrypted zip entries are not supported");
        }
        let is_manifest = components.as_deref().and_then(manifest_name).is_some();
        let mut captured = None;
        if capture_manifests
            && reasons.is_empty()
            && kind == EntryKind::File
            && is_manifest
            && declared_size <= MANIFEST_CAP
        {
            captured = Some(Vec::new());
        }
        if capture_manifests
            && reasons.is_empty()
            && kind == EntryKind::File
            && is_manifest
            && declared_size > MANIFEST_CAP
        {
            scan.manifest_issues.push(format!(
                "embedded checksum manifest \"{raw}\" is larger than {} and was not checked",
                util::human_bytes(MANIFEST_CAP)
            ));
        }

        if limits.max_size != 0 && declared_size > limits.max_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry size {} exceeds --max-size {}",
                    util::human_bytes(declared_size),
                    util::human_bytes(limits.max_size)
                ),
            );
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: declared_size,
                compressed_size: Some(compressed_size),
                mode,
                encrypted,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }

        let mut hasher = blake3::Hasher::new();
        let mut read_result = EntryRead::default();
        let mut actual_size = declared_size;
        let should_read = kind != EntryKind::Dir && !encrypted;
        if should_read {
            let cap = cap_for(limits, scan.total_size);
            read_result = read_entry_data(&mut entry, cap, &mut hasher, &mut captured);
            actual_size = read_result.bytes;
        }

        if let Some(error) = &read_result.error {
            push_reason(&mut reasons, format!("failed to read entry data: {error}"));
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: actual_size,
                compressed_size: Some(compressed_size),
                mode,
                encrypted,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }

        if limits.max_size != 0 && actual_size > limits.max_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry uncompressed size exceeds --max-size {}",
                    util::human_bytes(limits.max_size)
                ),
            );
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: actual_size,
                compressed_size: Some(compressed_size),
                mode,
                encrypted,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }

        if limits.max_total_size != 0
            && scan.total_size.saturating_add(actual_size) > limits.max_total_size
        {
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: actual_size,
                compressed_size: Some(compressed_size),
                mode,
                encrypted,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.total_size = scan.total_size.saturating_add(actual_size);
            scan.issues.push(format!(
                "archive total uncompressed size exceeds --max-total-size {}",
                util::human_bytes(limits.max_total_size)
            ));
            scan.complete = false;
            break;
        }

        if should_read && actual_size != declared_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry size mismatch (header declares {} bytes, read {})",
                    declared_size, actual_size
                ),
            );
        }

        let hash = if kind == EntryKind::File && read_result.error.is_none() && !encrypted {
            Some(hasher.finalize().to_hex().to_string())
        } else {
            None
        };
        if !should_read {
            captured = None;
        }
        scan.total_size = scan.total_size.saturating_add(actual_size);
        scan.entries.push(ScannedEntry {
            index,
            raw_path: raw,
            components,
            kind,
            size: actual_size,
            compressed_size: Some(compressed_size),
            mode,
            encrypted,
            violation: combine_reasons(&reasons),
            blake3: hash,
            manifest: captured,
        });

        if !scan.complete {
            break;
        }
        if let (Some(compressed), true) = (scan.ratio_compressed, scan.total_size > 0) {
            if exceeds_ratio(scan.total_size, compressed) {
                scan.issues.push(format!(
                    "archive expands to {} from {} compressed (compression ratio limit exceeded: 100x + 10 MiB)",
                    util::human_bytes(scan.total_size),
                    util::human_bytes(compressed)
                ));
                scan.complete = false;
                break;
            }
        }
    }
    Ok(scan)
}

/// Scan a tar or tar.gz stream, reading every entry fully.
fn scan_tar(
    archive: &PreparedArchive,
    limits: &Limits,
    capture_manifests: bool,
) -> Result<BaseScan> {
    let reader = open_stream(archive)?;
    let mut tar = tar::Archive::new(reader);
    let mut scan = BaseScan {
        complete: true,
        ratio_compressed: archive.ratio_source,
        ..Default::default()
    };
    let entries = match tar.entries() {
        Ok(entries) => entries,
        Err(error) => {
            scan.issues.push(format!("read tar archive: {error}"));
            scan.complete = false;
            return Ok(scan);
        }
    };

    for item in entries {
        if limits.max_entries != 0 && scan.entries.len() >= limits.max_entries {
            scan.issues.push(format!(
                "archive contains more than {} entries (raise --max-entries)",
                limits.max_entries
            ));
            scan.complete = false;
            break;
        }
        let mut entry = match item {
            Ok(entry) => entry,
            Err(error) => {
                scan.issues.push(format!("read tar archive: {error}"));
                scan.complete = false;
                break;
            }
        };
        let index = scan.entries.len();
        let raw_bytes = entry.path_bytes().into_owned();
        let kind = tar_entry_kind(entry.header().entry_type());
        let declared_size = entry.size();
        let mode = entry.header().mode().ok();
        let (raw, components, mut reasons) = validate_scanned_path(&raw_bytes, kind, limits);
        let is_manifest = components.as_deref().and_then(manifest_name).is_some();
        let mut captured = None;
        if capture_manifests
            && reasons.is_empty()
            && kind == EntryKind::File
            && is_manifest
            && declared_size <= MANIFEST_CAP
        {
            captured = Some(Vec::new());
        }
        if capture_manifests
            && reasons.is_empty()
            && kind == EntryKind::File
            && is_manifest
            && declared_size > MANIFEST_CAP
        {
            scan.manifest_issues.push(format!(
                "embedded checksum manifest \"{raw}\" is larger than {} and was not checked",
                util::human_bytes(MANIFEST_CAP)
            ));
        }

        if limits.max_size != 0 && declared_size > limits.max_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry size {} exceeds --max-size {}",
                    util::human_bytes(declared_size),
                    util::human_bytes(limits.max_size)
                ),
            );
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: declared_size,
                compressed_size: None,
                mode,
                encrypted: false,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }

        let mut hasher = blake3::Hasher::new();
        let read_result = read_entry_data(
            &mut entry,
            cap_for(limits, scan.total_size),
            &mut hasher,
            &mut captured,
        );
        if let Some(error) = &read_result.error {
            push_reason(&mut reasons, format!("failed to read entry data: {error}"));
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: read_result.bytes,
                compressed_size: None,
                mode,
                encrypted: false,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }
        if limits.max_size != 0 && read_result.bytes > limits.max_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry uncompressed size exceeds --max-size {}",
                    util::human_bytes(limits.max_size)
                ),
            );
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: read_result.bytes,
                compressed_size: None,
                mode,
                encrypted: false,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.complete = false;
            break;
        }
        if limits.max_total_size != 0
            && scan.total_size.saturating_add(read_result.bytes) > limits.max_total_size
        {
            scan.entries.push(ScannedEntry {
                index,
                raw_path: raw,
                components,
                kind,
                size: read_result.bytes,
                compressed_size: None,
                mode,
                encrypted: false,
                violation: combine_reasons(&reasons),
                blake3: None,
                manifest: None,
            });
            scan.total_size = scan.total_size.saturating_add(read_result.bytes);
            scan.issues.push(format!(
                "archive total uncompressed size exceeds --max-total-size {}",
                util::human_bytes(limits.max_total_size)
            ));
            scan.complete = false;
            break;
        }
        if read_result.bytes != declared_size {
            push_reason(
                &mut reasons,
                format!(
                    "entry size mismatch (header declares {} bytes, read {})",
                    declared_size, read_result.bytes
                ),
            );
        }
        let hash = if kind == EntryKind::File && read_result.error.is_none() {
            Some(hasher.finalize().to_hex().to_string())
        } else {
            None
        };
        scan.total_size = scan.total_size.saturating_add(read_result.bytes);
        scan.entries.push(ScannedEntry {
            index,
            raw_path: raw,
            components,
            kind,
            size: read_result.bytes,
            compressed_size: None,
            mode,
            encrypted: false,
            violation: combine_reasons(&reasons),
            blake3: hash,
            manifest: captured,
        });
        if let (Some(compressed), true) = (scan.ratio_compressed, scan.total_size > 0) {
            if exceeds_ratio(scan.total_size, compressed) {
                scan.issues.push(format!(
                    "archive expands to {} from {} compressed (compression ratio limit exceeded: 100x + 10 MiB)",
                    util::human_bytes(scan.total_size),
                    util::human_bytes(compressed)
                ));
                scan.complete = false;
                break;
            }
        }
    }
    Ok(scan)
}

fn scan_archive(
    archive: &PreparedArchive,
    limits: &Limits,
    capture_manifests: bool,
) -> Result<BaseScan> {
    match archive.format {
        ReadFormat::Zip => scan_zip(archive, limits, capture_manifests),
        ReadFormat::Tar | ReadFormat::TarGz => scan_tar(archive, limits, capture_manifests),
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum EntryState {
    Extract,
    Skip(String),
    Violation(String),
}

struct PlannedEntry {
    scan: ScannedEntry,
    target: Option<String>,
    target_components: Vec<String>,
    state: EntryState,
}

struct ExtractPlan {
    entries: Vec<PlannedEntry>,
    issues: Vec<String>,
    complete: bool,
    total_size: u64,
}

impl ExtractPlan {
    fn has_violations(&self) -> bool {
        !self.issues.is_empty()
            || self
                .entries
                .iter()
                .any(|entry| matches!(entry.state, EntryState::Violation(_)))
    }

    fn counts(&self) -> (usize, usize, usize, usize) {
        let mut files = 0;
        let mut dirs = 0;
        let mut skipped = 0;
        let mut violations = 0;
        for entry in &self.entries {
            match entry.state {
                EntryState::Extract => {
                    if entry.scan.kind == EntryKind::File {
                        files += 1;
                    } else {
                        dirs += 1;
                    }
                }
                EntryState::Skip(_) => skipped += 1,
                EntryState::Violation(_) => violations += 1,
            }
        }
        (files, dirs, skipped, violations)
    }

    fn planned_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|entry| {
                matches!(entry.state, EntryState::Extract) && entry.scan.kind == EntryKind::File
            })
            .map(|entry| entry.scan.size)
            .sum()
    }

    fn violation_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        for entry in &self.entries {
            if let EntryState::Violation(reason) = &entry.state {
                reasons.push(format!("{}: {reason}", entry.scan.raw_path));
            }
        }
        reasons.extend(self.issues.iter().cloned());
        reasons
    }
}

fn plan_extract(scan: BaseScan, strip: usize) -> ExtractPlan {
    let mut plan = ExtractPlan {
        entries: Vec::new(),
        issues: scan.issues,
        complete: scan.complete,
        total_size: scan.total_size,
    };
    let mut tracker = CollisionTracker::default();
    for scanned in scan.entries {
        let mut target = None;
        let mut target_components = Vec::new();
        let state;
        if let Some(reason) = &scanned.violation {
            state = EntryState::Violation(reason.clone());
        } else if scanned
            .components
            .as_ref()
            .map(|components| components.is_empty())
            .unwrap_or(false)
        {
            state = EntryState::Skip("archive root directory".to_string());
        } else if let Some(components) = scanned.components.as_ref() {
            if strip >= components.len() {
                state = EntryState::Skip(format!("removed by --strip-components {strip}"));
            } else {
                let stripped = components[strip..].to_vec();
                let result = if scanned.kind == EntryKind::Dir {
                    tracker.add_dir(&stripped)
                } else {
                    tracker.add_file(&stripped)
                };
                match result {
                    Ok(()) => {
                        target = Some(stripped.join("/"));
                        target_components = stripped;
                        state = EntryState::Extract;
                    }
                    Err(reason) => state = EntryState::Violation(reason),
                }
            }
        } else {
            state = EntryState::Violation("unsafe path".to_string());
        }
        plan.entries.push(PlannedEntry {
            scan: scanned,
            target,
            target_components,
            state,
        });
    }
    plan
}

/// Check destinations in a read-only pass and mark conflicts.
fn check_destinations(plan: &mut ExtractPlan, output: &Path, overwrite: bool) {
    match fs::metadata(output) {
        Ok(meta) if !meta.is_dir() => {
            plan.issues.push(format!(
                "output {} exists and is not a directory",
                output.display()
            ));
            return;
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            plan.issues.push(format!(
                "cannot inspect output {}: {error}",
                output.display()
            ));
            return;
        }
    }

    let mut problems: Vec<(usize, String)> = Vec::new();
    for (index, entry) in plan.entries.iter().enumerate() {
        if !matches!(entry.state, EntryState::Extract) {
            continue;
        }
        let is_dir = entry.scan.kind == EntryKind::Dir;
        let components = &entry.target_components;
        let mut current = output.to_path_buf();
        let mut conflict = None;
        for (position, component) in components.iter().enumerate() {
            current.push(component);
            let is_last = position + 1 == components.len();
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        conflict = Some(format!(
                            "destination {} is a symbolic link",
                            current.display()
                        ));
                        break;
                    }
                    if !is_last || is_dir {
                        if !meta.is_dir() {
                            conflict = Some(format!(
                                "destination {} exists and is not a directory",
                                current.display()
                            ));
                            break;
                        }
                    } else if meta.is_dir() {
                        conflict =
                            Some(format!("destination {} is a directory", current.display()));
                        break;
                    } else if !overwrite {
                        conflict = Some(format!(
                            "destination {} already exists (use --overwrite)",
                            current.display()
                        ));
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => {
                    conflict = Some(format!(
                        "cannot inspect destination {}: {error}",
                        current.display()
                    ));
                    break;
                }
            }
        }
        if let Some(reason) = conflict {
            problems.push((index, reason));
        }
    }
    for (index, reason) in problems {
        plan.entries[index].state = EntryState::Violation(reason);
    }
}

#[derive(Debug, Default)]
struct AppliedEntry {
    bytes: u64,
    blake3: Option<String>,
    verified: bool,
}

#[derive(Debug, Default)]
struct ApplyOutcome {
    entries: HashMap<usize, AppliedEntry>,
    files: usize,
    directories: usize,
    bytes: u64,
    verified: usize,
    failure: Option<(Option<usize>, String)>,
}

fn ensure_output_root(output: &Path) -> Result<()> {
    match fs::metadata(output) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => bail!("output {} exists and is not a directory", output.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir_all(output)
            .with_context(|| format!("create output directory {}", output.display())),
        Err(error) => Err(error).with_context(|| format!("inspect output {}", output.display())),
    }
}

fn ensure_safe_dir(output: &Path, components: &[String]) -> Result<PathBuf> {
    let mut current = output.to_path_buf();
    for component in components {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!(
                        "refusing to follow symbolic link at {} while creating directories",
                        current.display()
                    );
                }
                if !meta.is_dir() {
                    bail!("{} exists and is not a directory", current.display());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&current)
                            .with_context(|| format!("inspect directory {}", current.display()))?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            bail!("{} exists and is not a directory", current.display());
                        }
                    }
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("create directory {}", current.display()))
                    }
                }
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect destination {}", current.display()))
            }
        }
    }
    Ok(current)
}

/// Remove an existing regular file when --overwrite allows it, and refuse
/// symlinks or directories.
fn prepare_file_target(output: &Path, components: &[String], overwrite: bool) -> Result<PathBuf> {
    if components.is_empty() {
        bail!("empty extraction target");
    }
    let parent = ensure_safe_dir(output, &components[..components.len() - 1])?;
    let target = parent.join(&components[components.len() - 1]);
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!("refusing to overwrite symbolic link {}", target.display());
            }
            if !meta.is_file() {
                bail!(
                    "destination {} exists and is not a regular file",
                    target.display()
                );
            }
            if !overwrite {
                bail!(
                    "destination {} already exists (use --overwrite)",
                    target.display()
                );
            }
            fs::remove_file(&target)
                .with_context(|| format!("remove existing {}", target.display()))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect destination {}", target.display()))
        }
    }
    Ok(target)
}

fn write_extracted_file<R: Read>(
    target: &Path,
    reader: &mut R,
    cap: Option<u64>,
    expected: u64,
    verify: bool,
) -> Result<AppliedEntry> {
    let file = match OpenOptions::new().write(true).create_new(true).open(target) {
        Ok(file) => file,
        Err(error) => {
            return Err(error).with_context(|| format!("create {}", target.display()));
        }
    };
    let mut file = file;
    let mut hasher = blake3::Hasher::new();
    let write_result = (|| -> Result<(u64, bool)> {
        let mut writer = HashingWriter {
            inner: &mut file,
            hasher: &mut hasher,
        };
        let (written, exceeded) = copy_capped(reader, &mut writer, cap)
            .with_context(|| format!("write {}", target.display()))?;
        writer
            .flush()
            .with_context(|| format!("flush {}", target.display()))?;
        Ok((written, exceeded))
    })();
    let (written, exceeded) = match write_result {
        Ok(values) => values,
        Err(error) => {
            drop(file);
            let _ = fs::remove_file(target);
            return Err(error);
        }
    };
    drop(file);
    if exceeded {
        let _ = fs::remove_file(target);
        bail!(
            "extracted data exceeds the configured size limits for {}",
            target.display()
        );
    }
    if written != expected {
        let _ = fs::remove_file(target);
        bail!(
            "archive entry size changed after planning for {} (expected {} bytes, wrote {})",
            target.display(),
            expected,
            written
        );
    }
    let hash = hasher.finalize().to_hex().to_string();
    if verify {
        let metadata =
            fs::metadata(target).with_context(|| format!("inspect {}", target.display()))?;
        if metadata.len() != written {
            let _ = fs::remove_file(target);
            bail!(
                "verification failed: {} has {} bytes, expected {}",
                target.display(),
                metadata.len(),
                written
            );
        }
        let actual_hash = blake3_file(target)?;
        if actual_hash != hash {
            let _ = fs::remove_file(target);
            bail!(
                "verification failed: BLAKE3 mismatch for {}",
                target.display()
            );
        }
    }
    Ok(AppliedEntry {
        bytes: written,
        blake3: Some(hash),
        verified: verify,
    })
}

fn apply_extract_zip(
    archive: &PreparedArchive,
    plan: &ExtractPlan,
    args: &ArchiveExtractArgs,
    limits: &Limits,
    outcome: &mut ApplyOutcome,
) -> Result<()> {
    let file =
        File::open(&archive.path).with_context(|| format!("open {}", archive.path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("open zip archive {}", archive.original.display()))?;
    for entry in &plan.entries {
        if !matches!(entry.state, EntryState::Extract) {
            continue;
        }
        let index = entry.scan.index;
        let result = (|| -> Result<Option<AppliedEntry>> {
            match entry.scan.kind {
                EntryKind::Dir => {
                    ensure_safe_dir(&args.output, &entry.target_components)?;
                    Ok(None)
                }
                EntryKind::File => {
                    let mut zip_entry = zip.by_index(index).with_context(|| {
                        format!("read archive entry \"{}\"", entry.scan.raw_path)
                    })?;
                    if zip_entry.name_raw() != entry.scan.raw_path.as_bytes() {
                        bail!(
                            "archive entry #{} changed between planning and extraction",
                            index + 1
                        );
                    }
                    let target = prepare_file_target(
                        &args.output,
                        &entry.target_components,
                        args.overwrite,
                    )?;
                    let cap = cap_for(limits, outcome.bytes);
                    let applied = write_extracted_file(
                        &target,
                        &mut zip_entry,
                        cap,
                        entry.scan.size,
                        args.verify,
                    )?;
                    Ok(Some(applied))
                }
                _ => bail!("internal error: unsafe entry reached extraction"),
            }
        })();
        match result {
            Ok(Some(applied)) => {
                outcome.files += 1;
                outcome.bytes += applied.bytes;
                if applied.verified {
                    outcome.verified += 1;
                }
                outcome.entries.insert(index, applied);
            }
            Ok(None) => {
                outcome.directories += 1;
                outcome.entries.insert(
                    index,
                    AppliedEntry {
                        bytes: 0,
                        blake3: None,
                        verified: false,
                    },
                );
            }
            Err(error) => {
                outcome.failure = Some((Some(index), error.to_string()));
                return Err(error);
            }
        }
    }
    Ok(())
}

fn apply_extract_tar(
    archive: &PreparedArchive,
    plan: &ExtractPlan,
    args: &ArchiveExtractArgs,
    limits: &Limits,
    outcome: &mut ApplyOutcome,
) -> Result<()> {
    let reader = open_stream(archive)?;
    let mut tar = tar::Archive::new(reader);
    let entries = tar.entries().context("read tar entries")?;
    let mut position = 0usize;
    for item in entries {
        let mut entry = match item {
            Ok(entry) => entry,
            Err(error) => {
                outcome.failure = Some((None, format!("read tar archive: {error}")));
                return Err(error).context("read tar archive");
            }
        };
        let Some(planned) = plan.entries.get(position) else {
            outcome.failure = Some((
                None,
                "archive contains more entries than planned".to_string(),
            ));
            bail!("archive contains more entries than planned; it changed while extracting");
        };
        let index = planned.scan.index;
        if entry.path_bytes().as_ref() != planned.scan.raw_path.as_bytes() {
            outcome.failure = Some((
                Some(index),
                "archive entry changed between planning and extraction".to_string(),
            ));
            bail!(
                "archive entry #{} changed between planning and extraction",
                index + 1
            );
        }
        if matches!(planned.state, EntryState::Extract) {
            let result = (|| -> Result<Option<AppliedEntry>> {
                match planned.scan.kind {
                    EntryKind::Dir => {
                        ensure_safe_dir(&args.output, &planned.target_components)?;
                        Ok(None)
                    }
                    EntryKind::File => {
                        let target = prepare_file_target(
                            &args.output,
                            &planned.target_components,
                            args.overwrite,
                        )?;
                        let cap = cap_for(limits, outcome.bytes);
                        let applied = write_extracted_file(
                            &target,
                            &mut entry,
                            cap,
                            planned.scan.size,
                            args.verify,
                        )?;
                        Ok(Some(applied))
                    }
                    _ => bail!("internal error: unsafe entry reached extraction"),
                }
            })();
            match result {
                Ok(Some(applied)) => {
                    outcome.files += 1;
                    outcome.bytes += applied.bytes;
                    if applied.verified {
                        outcome.verified += 1;
                    }
                    outcome.entries.insert(index, applied);
                }
                Ok(None) => {
                    outcome.directories += 1;
                    outcome.entries.insert(
                        index,
                        AppliedEntry {
                            bytes: 0,
                            blake3: None,
                            verified: false,
                        },
                    );
                }
                Err(error) => {
                    outcome.failure = Some((Some(index), error.to_string()));
                    return Err(error);
                }
            }
        }
        position += 1;
    }
    if position != plan.entries.len() {
        outcome.failure = Some((
            None,
            "archive ended before the planned entries were read".to_string(),
        ));
        bail!("archive ended before all planned entries were read; it changed while extracting");
    }
    Ok(())
}

fn apply_extract(
    archive: &PreparedArchive,
    plan: &ExtractPlan,
    args: &ArchiveExtractArgs,
    limits: &Limits,
    outcome: &mut ApplyOutcome,
) -> Result<()> {
    ensure_output_root(&args.output)?;
    let result = match archive.format {
        ReadFormat::Zip => apply_extract_zip(archive, plan, args, limits, outcome),
        ReadFormat::Tar | ReadFormat::TarGz => {
            apply_extract_tar(archive, plan, args, limits, outcome)
        }
    };
    if let Err(error) = &result {
        if outcome.failure.is_none() {
            outcome.failure = Some((None, error.to_string()));
        }
    }
    result
}

fn extract_status(
    entry: &PlannedEntry,
    will_apply: bool,
    outcome: &ApplyOutcome,
) -> (&'static str, Option<String>) {
    match &entry.state {
        EntryState::Violation(reason) => ("violation", Some(reason.clone())),
        EntryState::Skip(reason) => ("skipped", Some(reason.clone())),
        EntryState::Extract => {
            if !will_apply {
                ("planned", None)
            } else if outcome.entries.contains_key(&entry.scan.index) {
                ("extracted", None)
            } else if let Some((Some(failed_index), message)) = &outcome.failure {
                if *failed_index == entry.scan.index {
                    ("failed", Some(message.clone()))
                } else {
                    (
                        "pending",
                        Some("not attempted: extraction stopped after an error".to_string()),
                    )
                }
            } else if outcome.failure.is_some() {
                (
                    "pending",
                    Some("not attempted: extraction stopped after an error".to_string()),
                )
            } else {
                ("pending", Some("not attempted".to_string()))
            }
        }
    }
}

fn extract_entry_json(
    entry: &PlannedEntry,
    status: &str,
    reason: Option<&str>,
    outcome: &ApplyOutcome,
) -> Value {
    let applied = outcome.entries.get(&entry.scan.index);
    let hash = applied
        .and_then(|applied| applied.blake3.clone())
        .or_else(|| entry.scan.blake3.clone());
    let verified = if entry.scan.kind == EntryKind::File {
        applied
            .map(|applied| applied.verified)
            .map(Value::Bool)
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    json!({
        "index": entry.scan.index,
        "path": entry.scan.raw_path,
        "target": entry.target,
        "kind": entry.scan.kind.label(),
        "size": entry.scan.size,
        "compressed_size": entry.scan.compressed_size,
        "mode": mode_number(entry.scan.mode),
        "mode_octal": mode_octal(entry.scan.mode),
        "depth": entry.scan.components.as_ref().map(|components| components.len()).unwrap_or(0),
        "encrypted": entry.scan.encrypted,
        "status": status,
        "reason": reason,
        "blake3": hash,
        "verified": verified,
    })
}

fn emit_extract_report(
    ctx: &TbxContext,
    archive: &PreparedArchive,
    args: &ArchiveExtractArgs,
    plan: &ExtractPlan,
    outcome: &ApplyOutcome,
    will_apply: bool,
    attempted: bool,
) -> Result<()> {
    let (files, directories, skipped, violation_entries) = plan.counts();
    let planned_bytes = plan.planned_bytes();
    let violation_reasons = plan.violation_reasons();

    let mut messages: Vec<(usize, String)> = Vec::new();
    for entry in &plan.entries {
        let (status, reason) = extract_status(entry, will_apply, outcome);
        let failure = matches!(status, "violation" | "failed" | "pending");
        if failure {
            if let Some(reason) = &reason {
                messages.push((
                    entry.scan.index,
                    format!("{}: {reason}", entry.scan.raw_path),
                ));
            }
        }
        if ctx.json {
            let data = extract_entry_json(entry, status, reason.as_deref(), outcome);
            let mut errors = Vec::new();
            if failure {
                errors.push(
                    reason
                        .clone()
                        .unwrap_or_else(|| "extraction failed".to_string()),
                );
            }
            tbx_core::json::emit_json(&data, errors.is_empty(), &[], &errors);
        } else {
            match status {
                "planned" => ctx.say(&format!(
                    "plan       {} -> {} ({})",
                    entry.scan.raw_path,
                    entry.target.as_deref().unwrap_or("-"),
                    util::human_bytes(entry.scan.size)
                )),
                "extracted" => ctx.say(&format!(
                    "extract    {} -> {} ({})",
                    entry.scan.raw_path,
                    entry.target.as_deref().unwrap_or("-"),
                    util::human_bytes(entry.scan.size)
                )),
                "skipped" => ctx.say(&format!(
                    "skip       {}: {}",
                    entry.scan.raw_path,
                    reason.as_deref().unwrap_or("skipped")
                )),
                "violation" => ctx.say(&format!(
                    "VIOLATION  {}: {}",
                    entry.scan.raw_path,
                    reason.as_deref().unwrap_or("unsafe")
                )),
                "failed" => ctx.say(&format!(
                    "FAILED     {}: {}",
                    entry.scan.raw_path,
                    reason.as_deref().unwrap_or("failed")
                )),
                _ => ctx.say(&format!(
                    "pending    {}: {}",
                    entry.scan.raw_path,
                    reason.as_deref().unwrap_or("not attempted")
                )),
            }
        }
    }

    if let Some((_, message)) = &outcome.failure {
        messages.push((usize::MAX, message.clone()));
    }
    let issues = &plan.issues;
    let mut errors = violation_reasons;
    for (_, message) in &messages {
        if !errors.contains(message) {
            errors.push(message.clone());
        }
    }
    let mut warnings = Vec::new();
    if !will_apply {
        warnings.push("preview only: nothing was written (pass --apply to extract)".to_string());
    }
    let applied = attempted && !plan.has_violations();
    let summary = json!({
        "archive": archive.original.display().to_string(),
        "output": args.output.display().to_string(),
        "format": archive.detected,
        "age_encrypted": archive.age_encrypted,
        "applied": applied,
        "entries": plan.entries.len(),
        "files": files,
        "directories": directories,
        "skipped": skipped,
        "unsafe": violation_entries,
        "archive_issues": issues,
        "complete": plan.complete,
        "bytes": planned_bytes,
        "total_bytes": plan.total_size,
        "extracted_files": outcome.files,
        "extracted_directories": outcome.directories,
        "bytes_written": outcome.bytes,
        "verified_files": outcome.verified,
    });
    let ok = errors.is_empty();
    if ctx.json {
        tbx_core::json::emit_json(&summary, ok, &warnings, &errors);
    } else {
        for warning in &warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        if will_apply {
            ctx.say(&format!(
                "archive: {} entries ({} files, {} directories, {} skipped, {} violations), {} extracted, {} written",
                plan.entries.len(),
                files,
                directories,
                skipped,
                violation_entries,
                outcome.files,
                util::human_bytes(outcome.bytes)
            ));
            if args.verify && outcome.files > 0 {
                ctx.say(&format!(
                    "verified {} extracted file(s) with BLAKE3",
                    outcome.verified
                ));
            }
        } else {
            ctx.say(&format!(
                "archive: {} entries ({} files, {} directories, {} skipped, {} violations), {} to extract",
                plan.entries.len(),
                files,
                directories,
                skipped,
                violation_entries,
                util::human_bytes(planned_bytes)
            ));
        }
        if plan.has_violations() {
            ctx.say("refused: nothing was extracted");
        }
    }
    Ok(())
}

fn extract_command(args: &ArchiveExtractArgs, ctx: &TbxContext) -> Result<()> {
    let limits = Limits::new(
        args.max_entries,
        &args.max_size,
        &args.max_total_size,
        args.max_depth,
    )?;
    let archive = prepare_archive(&args.archive, args.identity.as_deref(), true)?;
    let scan = scan_archive(&archive, &limits, false)?;
    let mut plan = plan_extract(scan, args.strip_components);
    check_destinations(&mut plan, &args.output, args.overwrite);

    let will_apply = args.apply && !ctx.dry_run;
    let refused = plan.has_violations();
    let mut outcome = ApplyOutcome::default();
    let mut apply_error: Option<anyhow::Error> = None;
    if will_apply && !refused {
        if let Err(error) = apply_extract(&archive, &plan, args, &limits, &mut outcome) {
            if outcome.failure.is_none() {
                outcome.failure = Some((None, error.to_string()));
            }
            apply_error = Some(error);
        }
    }

    emit_extract_report(ctx, &archive, args, &plan, &outcome, will_apply, will_apply)?;

    if refused {
        let reasons = plan.violation_reasons();
        let first = reasons
            .first()
            .cloned()
            .unwrap_or_else(|| "safety violation".to_string());
        bail!(
            "archive refused: {} safety violation(s); nothing was extracted (first: {first})",
            reasons.len()
        );
    }
    if let Some(error) = apply_error {
        return Err(error);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

fn list_command(args: &ArchiveListArgs, ctx: &TbxContext) -> Result<()> {
    let archive = prepare_archive(&args.archive, None, false)?;
    let (entries, issues) = collect_list_entries(&archive)?;
    let files = entries
        .iter()
        .filter(|entry| entry["kind"] == "file")
        .count();
    let directories = entries
        .iter()
        .filter(|entry| entry["kind"] == "dir")
        .count();
    let unsafe_count = entries
        .iter()
        .filter(|entry| entry["unsafe"] == true)
        .count();
    let data = json!({
        "archive": args.archive.display().to_string(),
        "format": archive.detected,
        "age_encrypted": archive.age_encrypted,
        "size": archive.source_size,
        "entries": entries,
        "counts": {
            "entries": entries.len(),
            "files": files,
            "directories": directories,
            "unsafe": unsafe_count,
        },
        "issues": issues,
    });
    if ctx.json {
        let mut warnings = Vec::new();
        if unsafe_count > 0 {
            warnings.push(format!(
                "{unsafe_count} entry/entries are unsafe to extract"
            ));
        }
        let ok = issues.is_empty();
        tbx_core::json::emit_json(&data, ok, &warnings, &issues);
    } else {
        for entry in &data["entries"].as_array().cloned().unwrap_or_default() {
            let index = entry["index"].as_u64().unwrap_or(0);
            let kind = entry["kind"].as_str().unwrap_or("?");
            let path = entry["path"].as_str().unwrap_or("");
            let size = entry["size"].as_u64().unwrap_or(0);
            let mode = entry["mode_octal"].as_str().unwrap_or("----");
            let mut notes = Vec::new();
            if entry["encrypted"].as_bool().unwrap_or(false) {
                notes.push("encrypted".to_string());
            }
            if entry["unsafe"].as_bool().unwrap_or(false) {
                notes.push(format!(
                    "UNSAFE: {}",
                    entry["reason"].as_str().unwrap_or("unsafe")
                ));
            }
            let suffix = if notes.is_empty() {
                String::new()
            } else {
                format!(" [{}]", notes.join("; "))
            };
            ctx.say(&format!(
                "{:>4}  {:<8}  {:<5}  {:>10}  {}{}",
                index + 1,
                kind,
                mode,
                util::human_bytes(size),
                path,
                suffix
            ));
        }
        ctx.say(&format!(
            "{} entries: {} files, {} directories, {} unsafe ({} archive)",
            entries.len(),
            files,
            directories,
            unsafe_count,
            archive.detected
        ));
        for issue in &issues {
            ctx.say(&format!("issue: {issue}"));
        }
    }
    if !issues.is_empty() {
        bail!("archive listing failed: {}", issues.join("; "));
    }
    Ok(())
}

fn collect_list_entries(archive: &PreparedArchive) -> Result<(Vec<Value>, Vec<String>)> {
    let mut entries = Vec::new();
    let mut issues = Vec::new();
    let mut tracker = CollisionTracker::default();
    match archive.format {
        ReadFormat::Zip => {
            let file = File::open(&archive.path)
                .with_context(|| format!("open {}", archive.path.display()))?;
            let mut zip = zip::ZipArchive::new(file)
                .with_context(|| format!("open zip archive {}", archive.original.display()))?;
            for index in 0..zip.len() {
                let entry = match zip.by_index(index) {
                    Ok(entry) => entry,
                    Err(error) => {
                        issues.push(format!("read zip entry #{}: {error}", index + 1));
                        break;
                    }
                };
                let raw_bytes = entry.name_raw().to_vec();
                let mode = entry.unix_mode();
                let kind = zip_entry_kind(&raw_bytes, mode);
                let (raw, components, mut reasons) =
                    validate_scanned_path(&raw_bytes, kind, &Limits::default());
                if entry.encrypted() {
                    push_reason(&mut reasons, "encrypted zip entries are not supported");
                }
                if reasons.is_empty() && matches!(kind, EntryKind::File | EntryKind::Dir) {
                    if let Some(components) = components.as_ref().filter(|items| !items.is_empty())
                    {
                        let collision = if kind == EntryKind::Dir {
                            tracker.add_dir(components)
                        } else {
                            tracker.add_file(components)
                        };
                        if let Err(reason) = collision {
                            push_reason(&mut reasons, &reason);
                        }
                    }
                }
                let reason = combine_reasons(&reasons);
                let manifest = components.as_deref().and_then(manifest_name);
                entries.push(json!({
                    "index": index,
                    "path": raw,
                    "kind": kind.label(),
                    "size": entry.size(),
                    "compressed_size": entry.compressed_size(),
                    "mode": mode_number(mode),
                    "mode_octal": mode_octal(mode),
                    "encrypted": entry.encrypted(),
                    "safe": reason.is_none(),
                    "unsafe": reason.is_some(),
                    "reason": reason,
                    "checksums_manifest": manifest,
                }));
            }
        }
        ReadFormat::Tar | ReadFormat::TarGz => {
            let reader = open_stream(archive)?;
            let mut tar = tar::Archive::new(reader);
            let tar_entries = match tar.entries() {
                Ok(entries) => entries,
                Err(error) => {
                    issues.push(format!("read tar archive: {error}"));
                    return Ok((entries, issues));
                }
            };
            for (index, item) in tar_entries.enumerate() {
                let entry = match item {
                    Ok(entry) => entry,
                    Err(error) => {
                        issues.push(format!("read tar archive: {error}"));
                        break;
                    }
                };
                let raw_bytes = entry.path_bytes().into_owned();
                let kind = tar_entry_kind(entry.header().entry_type());
                let mode = entry.header().mode().ok();
                let (raw, components, mut reasons) =
                    validate_scanned_path(&raw_bytes, kind, &Limits::default());
                if reasons.is_empty() && matches!(kind, EntryKind::File | EntryKind::Dir) {
                    if let Some(components) = components.as_ref().filter(|items| !items.is_empty())
                    {
                        let collision = if kind == EntryKind::Dir {
                            tracker.add_dir(components)
                        } else {
                            tracker.add_file(components)
                        };
                        if let Err(reason) = collision {
                            push_reason(&mut reasons, &reason);
                        }
                    }
                }
                let reason = combine_reasons(&reasons);
                let manifest = components.as_deref().and_then(manifest_name);
                entries.push(json!({
                    "index": index,
                    "path": raw,
                    "kind": kind.label(),
                    "size": entry.size(),
                    "compressed_size": Value::Null,
                    "mode": mode_number(mode),
                    "mode_octal": mode_octal(mode),
                    "encrypted": false,
                    "safe": reason.is_none(),
                    "unsafe": reason.is_some(),
                    "reason": reason,
                    "checksums_manifest": manifest,
                }));
            }
        }
    }
    Ok((entries, issues))
}

// ---------------------------------------------------------------------------
// Verification and checksums
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ChecksumOutcome {
    requested: bool,
    manifest: Option<String>,
    failures: Vec<String>,
    entry_failures: HashMap<usize, String>,
    warnings: Vec<String>,
    checked: usize,
    matched: usize,
}

fn is_hex_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn checksum_key(components: &[String]) -> String {
    components.join("/")
}

fn parse_checksums_text(data: &[u8], failures: &mut Vec<String>) -> Vec<(String, String)> {
    let text = match std::str::from_utf8(data) {
        Ok(text) => text,
        Err(_) => {
            failures.push("CHECKSUMS manifest is not valid UTF-8".to_string());
            return Vec::new();
        }
    };
    let mut entries = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim_start();
        let path = rest.strip_prefix('*').unwrap_or(rest);
        if !is_hex_64(hash) || path.is_empty() {
            failures.push(format!(
                "invalid CHECKSUMS line {}: expected '<64-hex-blake3>  <path>'",
                number + 1
            ));
            continue;
        }
        match normalize_entry_path(path) {
            Ok(components) if !components.is_empty() => {
                entries.push((components.join("/"), hash.to_ascii_lowercase()));
            }
            Ok(_) => failures.push(format!("invalid CHECKSUMS line {}: empty path", number + 1)),
            Err(reason) => failures.push(format!(
                "unsafe path in CHECKSUMS line {}: {reason}",
                number + 1
            )),
        }
    }
    entries
}

fn parse_checksum_object(value: &Value, failures: &mut Vec<String>) -> Option<(String, String)> {
    let path = value.get("path").and_then(Value::as_str);
    let hash = value
        .get("blake3")
        .and_then(Value::as_str)
        .or_else(|| value.get("hash").and_then(Value::as_str));
    match (path, hash) {
        (Some(path), Some(hash)) => {
            if !is_hex_64(hash) {
                failures.push(format!(
                    "invalid checksum for \"{path}\": expected 64 hex characters"
                ));
                return None;
            }
            match normalize_entry_path(path) {
                Ok(components) if !components.is_empty() => {
                    Some((components.join("/"), hash.to_ascii_lowercase()))
                }
                Ok(_) => {
                    failures.push("invalid checksum entry: empty path".to_string());
                    None
                }
                Err(reason) => {
                    failures.push(format!("unsafe path in checksum manifest: {reason}"));
                    None
                }
            }
        }
        _ => {
            failures.push(
                "invalid checksum entry: expected {\"path\": ..., \"blake3\"|\"hash\": ...}"
                    .to_string(),
            );
            None
        }
    }
}

fn parse_checksums_json(data: &[u8], failures: &mut Vec<String>) -> Vec<(String, String)> {
    let value: Value = match serde_json::from_slice(data) {
        Ok(value) => value,
        Err(error) => {
            failures.push(format!("invalid checksums.json: {error}"));
            return Vec::new();
        }
    };
    let mut entries = Vec::new();
    match value {
        Value::Object(map) => {
            if let Some(files) = map.get("files") {
                match files {
                    Value::Object(files_map) => {
                        for (path, hash_value) in files_map {
                            if let Some(hash) = hash_value.as_str() {
                                if !is_hex_64(hash) {
                                    failures.push(format!(
                                        "invalid checksum for \"{path}\": expected 64 hex characters"
                                    ));
                                    continue;
                                }
                                match normalize_entry_path(path) {
                                    Ok(components) if !components.is_empty() => entries
                                        .push((components.join("/"), hash.to_ascii_lowercase())),
                                    Ok(_) => failures
                                        .push("invalid checksum entry: empty path".to_string()),
                                    Err(reason) => failures.push(format!(
                                        "unsafe path in checksum manifest: {reason}"
                                    )),
                                }
                            } else if let Some(object) = hash_value.as_object() {
                                let hash = object
                                    .get("blake3")
                                    .and_then(Value::as_str)
                                    .or_else(|| object.get("hash").and_then(Value::as_str));
                                if let (Some(hash), true) = (hash, is_hex_64(hash.unwrap_or(""))) {
                                    match normalize_entry_path(path) {
                                        Ok(components) if !components.is_empty() => entries.push((
                                            components.join("/"),
                                            hash.to_ascii_lowercase(),
                                        )),
                                        Ok(_) => failures
                                            .push("invalid checksum entry: empty path".to_string()),
                                        Err(reason) => failures.push(format!(
                                            "unsafe path in checksum manifest: {reason}"
                                        )),
                                    }
                                } else {
                                    failures.push(format!(
                                        "invalid checksum for \"{path}\": expected a 64-character blake3 hex string"
                                    ));
                                }
                            } else {
                                failures.push(format!(
                                    "invalid checksum for \"{path}\": expected a string"
                                ));
                            }
                        }
                    }
                    Value::Array(items) => {
                        for item in items {
                            if let Some(entry) = parse_checksum_object(item, failures) {
                                entries.push(entry);
                            }
                        }
                    }
                    _ => failures.push(
                        "invalid checksums.json: \"files\" must be an object or array".to_string(),
                    ),
                }
            } else {
                for (path, hash_value) in map {
                    if let Some(hash) = hash_value.as_str() {
                        if !is_hex_64(hash) {
                            failures.push(format!(
                                "invalid checksum for \"{path}\": expected 64 hex characters"
                            ));
                            continue;
                        }
                        match normalize_entry_path(&path) {
                            Ok(components) if !components.is_empty() => {
                                entries.push((components.join("/"), hash.to_ascii_lowercase()))
                            }
                            Ok(_) => {
                                failures.push("invalid checksum entry: empty path".to_string())
                            }
                            Err(reason) => {
                                failures.push(format!("unsafe path in checksum manifest: {reason}"))
                            }
                        }
                    } else {
                        failures.push(format!(
                            "invalid checksums.json: entry \"{path}\" must map to a hash string"
                        ));
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(entry) = parse_checksum_object(&item, failures) {
                    entries.push(entry);
                }
            }
        }
        _ => failures.push("invalid checksums.json: expected an object or array".to_string()),
    }
    entries
}

fn compare_checksums(
    scan: &BaseScan,
    manifest_index: usize,
    listed: Vec<(String, String)>,
    outcome: &mut ChecksumOutcome,
) {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for entry in &scan.entries {
        if entry.kind != EntryKind::File || entry.violation.is_some() || entry.encrypted {
            continue;
        }
        if let Some(components) = &entry.components {
            if components.is_empty() {
                continue;
            }
            by_key
                .entry(checksum_key(components))
                .or_insert(entry.index);
        }
    }
    let mut listed_keys = std::collections::HashSet::new();
    for (key, expected) in listed {
        if !listed_keys.insert(key.clone()) {
            outcome
                .failures
                .push(format!("duplicate checksum entry for \"{key}\""));
            continue;
        }
        outcome.checked += 1;
        match by_key.get(&key) {
            Some(index) => {
                let entry = &scan.entries[*index];
                match &entry.blake3 {
                    Some(actual) if actual == &expected => outcome.matched += 1,
                    Some(actual) => {
                        let message = format!(
                            "checksum mismatch for \"{key}\": expected {expected}, got {actual}"
                        );
                        outcome
                            .entry_failures
                            .entry(*index)
                            .or_insert(message.clone());
                        outcome.failures.push(message);
                    }
                    None => {
                        let message = format!("checksum unavailable for \"{key}\"");
                        outcome
                            .entry_failures
                            .entry(*index)
                            .or_insert(message.clone());
                        outcome.failures.push(message);
                    }
                }
            }
            None => outcome
                .failures
                .push(format!("checksum manifest lists missing file \"{key}\"")),
        }
    }
    for entry in &scan.entries {
        if entry.kind != EntryKind::File || entry.violation.is_some() || entry.encrypted {
            continue;
        }
        if entry.index == manifest_index {
            continue;
        }
        if let Some(components) = &entry.components {
            if components.is_empty() {
                continue;
            }
            let key = checksum_key(components);
            if !listed_keys.contains(&key) {
                outcome.warnings.push(format!(
                    "archive entry \"{}\" is not listed in the checksum manifest",
                    key
                ));
            }
        }
    }
}

fn check_checksums(scan: &BaseScan, outcome: &mut ChecksumOutcome) {
    outcome.requested = true;
    let mut text_candidates = Vec::new();
    let mut json_candidates = Vec::new();
    for entry in &scan.entries {
        if entry.kind != EntryKind::File || entry.manifest.is_none() {
            continue;
        }
        match entry.components.as_deref().and_then(manifest_name) {
            Some("CHECKSUMS") => text_candidates.push(entry),
            Some("checksums.json") => json_candidates.push(entry),
            _ => {}
        }
    }
    if !scan.manifest_issues.is_empty() {
        outcome
            .failures
            .extend(scan.manifest_issues.iter().cloned());
    }
    let chosen = text_candidates
        .first()
        .copied()
        .or_else(|| json_candidates.first().copied());
    let Some(manifest_entry) = chosen else {
        let mut only_oversize = false;
        if !scan.manifest_issues.is_empty()
            && text_candidates.is_empty()
            && json_candidates.is_empty()
        {
            only_oversize = true;
        }
        if !only_oversize {
            outcome.warnings.push(
                "no CHECKSUMS or checksums.json manifest found in the archive; checksum comparison skipped"
                    .to_string(),
            );
        }
        return;
    };
    if text_candidates.len() > 1 || json_candidates.len() > 1 {
        outcome.warnings.push(
            "multiple checksum manifests found; only the first CHECKSUMS (or checksums.json) is used".to_string(),
        );
    }
    if !text_candidates.is_empty() && !json_candidates.is_empty() {
        outcome
            .warnings
            .push("both CHECKSUMS and checksums.json present; using CHECKSUMS".to_string());
    }
    let entry = manifest_entry;
    let data = entry.manifest.as_deref().unwrap_or(&[]);
    let name = manifest_name(entry.components.as_deref().unwrap_or(&[])).unwrap_or("CHECKSUMS");
    outcome.manifest = Some(format!("{} ({name})", entry.raw_path));
    let listed = if name == "CHECKSUMS" {
        parse_checksums_text(data, &mut outcome.failures)
    } else {
        parse_checksums_json(data, &mut outcome.failures)
    };
    compare_checksums(scan, entry.index, listed, outcome);
}

fn verify_command(args: &ArchiveVerifyArgs, ctx: &TbxContext) -> Result<()> {
    let limits = Limits::new(
        args.max_entries,
        &args.max_size,
        &args.max_total_size,
        args.max_depth,
    )?;
    let archive = prepare_archive(&args.archive, None, false)?;
    let mut scan = scan_archive(&archive, &limits, true)?;

    let mut checksum_tracker = CollisionTracker::default();
    for entry in &mut scan.entries {
        if entry.violation.is_some() {
            continue;
        }
        let Some(components) = &entry.components else {
            continue;
        };
        if components.is_empty() {
            continue;
        }
        let result = if entry.kind == EntryKind::Dir {
            checksum_tracker.add_dir(components)
        } else if entry.kind == EntryKind::File {
            checksum_tracker.add_file(components)
        } else {
            Ok(())
        };
        if let Err(reason) = result {
            entry.violation = Some(reason);
        }
    }

    let mut checksums = ChecksumOutcome::default();
    if args.checksums {
        check_checksums(&scan, &mut checksums);
    }

    let files = scan.files();
    let directories = scan.directories();
    let entries = scan.entries.len();
    let base_unsafe = scan
        .entries
        .iter()
        .filter(|entry| entry.violation.is_some())
        .count();

    let mut global_errors: Vec<String> = Vec::new();
    for entry in &scan.entries {
        let mut errors = Vec::new();
        if let Some(reason) = &entry.violation {
            errors.push(reason.clone());
        }
        if let Some(reason) = checksums.entry_failures.get(&entry.index) {
            errors.push(reason.clone());
        }
        let status = if errors.is_empty() { "ok" } else { "failed" };
        if !errors.is_empty() {
            global_errors.push(format!("{}: {}", entry.raw_path, errors.join("; ")));
        }
        let data = json!({
            "index": entry.index,
            "path": entry.raw_path,
            "kind": entry.kind.label(),
            "size": entry.size,
            "compressed_size": entry.compressed_size,
            "mode": mode_number(entry.mode),
            "mode_octal": mode_octal(entry.mode),
            "depth": entry.components.as_ref().map(|components| components.len()).unwrap_or(0),
            "encrypted": entry.encrypted,
            "blake3": entry.blake3,
            "status": status,
            "reason": if errors.is_empty() { None } else { Some(errors.join("; ")) },
        });
        if ctx.json {
            tbx_core::json::emit_json(&data, errors.is_empty(), &[], &errors);
        } else if errors.is_empty() {
            let hash = entry
                .blake3
                .as_deref()
                .map(|hash| format!(" blake3={hash}"))
                .unwrap_or_default();
            ctx.say(&format!(
                "ok      {:<6} {:>10}  {}{}",
                entry.kind.label(),
                util::human_bytes(entry.size),
                entry.raw_path,
                hash
            ));
        } else {
            ctx.say(&format!(
                "FAILED  {}: {}",
                entry.raw_path,
                errors.join("; ")
            ));
        }
    }
    let mut final_errors: Vec<String> = Vec::new();
    final_errors.extend(scan.issues.iter().cloned());
    for error in &global_errors {
        if !final_errors.contains(error) {
            final_errors.push(error.clone());
        }
    }
    for failure in &checksums.failures {
        // Entry-level checksum failures are already in global_errors; keep only
        // global manifest failures here to avoid duplicates.
        if !final_errors
            .iter()
            .any(|existing| existing.contains(failure))
        {
            final_errors.push(failure.clone());
        }
    }
    let ok = final_errors.is_empty();
    let summary = json!({
        "archive": args.archive.display().to_string(),
        "format": archive.detected,
        "age_encrypted": archive.age_encrypted,
        "applied": false,
        "entries": entries,
        "files": files,
        "directories": directories,
        "unsafe": base_unsafe,
        "bytes": scan.total_size,
        "complete": scan.complete,
        "archive_issues": scan.issues,
        "checksums": {
            "requested": checksums.requested,
            "manifest": checksums.manifest,
            "checked": checksums.checked,
            "matched": checksums.matched,
            "failures": checksums.failures,
        },
    });
    if ctx.json {
        tbx_core::json::emit_json(&summary, ok, &checksums.warnings, &final_errors);
    } else {
        for warning in &checksums.warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        if checksums.requested {
            ctx.say(&format!(
                "checksums: {} checked, {} matched, {} manifest failure(s)",
                checksums.checked,
                checksums.matched,
                checksums.failures.len()
            ));
        }
        ctx.say(&format!(
            "verify: {} entries ({} files, {} directories), {} bytes, {} failure(s) ({} archive)",
            entries,
            files,
            directories,
            util::human_bytes(scan.total_size),
            final_errors.len(),
            archive.detected
        ));
    }
    if !ok {
        let count = final_errors.len();
        let first = final_errors.first().cloned().unwrap_or_default();
        bail!("archive verification failed: {count} failure(s) (first: {first})");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Creation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CreateEntry {
    source: PathBuf,
    stored: String,
    components: Vec<String>,
    is_dir: bool,
    size: u64,
    mode: u32,
    mtime: Option<SystemTime>,
}

impl CreateEntry {
    fn kind(&self) -> &'static str {
        if self.is_dir {
            "dir"
        } else {
            "file"
        }
    }
}

struct ExternalTools {
    zstd: Option<PathBuf>,
    age: Option<PathBuf>,
}

fn external_tools() -> ExternalTools {
    ExternalTools {
        zstd: util::which("zstd"),
        age: util::which("age"),
    }
}

fn infer_create_format(output: &Path) -> Result<ArchiveFormat> {
    let mut name = output
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Some(stripped) = name.strip_suffix(".age") {
        name = stripped.to_string();
    }
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Ok(ArchiveFormat::TarGz)
    } else if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
        Ok(ArchiveFormat::TarZst)
    } else if name.ends_with(".tar") {
        Ok(ArchiveFormat::Tar)
    } else if name.ends_with(".zip") {
        Ok(ArchiveFormat::Zip)
    } else {
        bail!(
            "cannot infer archive format from output {} (use .zip, .tar, .tar.gz, .tgz, .tar.zst, or .tzst, or pass --format)",
            output.display()
        );
    }
}

fn validate_recipient(recipient: &str) -> Result<()> {
    if recipient.trim().is_empty() {
        bail!("--encrypt-recipient must not be empty");
    }
    if recipient.chars().any(|ch| ch.is_control()) {
        bail!("--encrypt-recipient must not contain control characters");
    }
    Ok(())
}

fn stored_base(canonical: &Path, cwd: &Path) -> Result<String> {
    if let Ok(relative) = canonical.strip_prefix(cwd) {
        if relative.as_os_str().is_empty() {
            return Ok(String::new());
        }
        let mut components = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(part) => {
                    let text = part.to_str().ok_or_else(|| {
                        anyhow!("input path {} is not valid UTF-8", canonical.display())
                    })?;
                    components.push(text.to_string());
                }
                Component::CurDir => {}
                _ => bail!(
                    "input path {} has an unsupported relative component",
                    canonical.display()
                ),
            }
        }
        Ok(components.join("/"))
    } else {
        let name = canonical
            .file_name()
            .ok_or_else(|| anyhow!("cannot determine a name for input {}", canonical.display()))?;
        let text = name
            .to_str()
            .ok_or_else(|| anyhow!("input path {} is not valid UTF-8", canonical.display()))?;
        Ok(text.to_string())
    }
}

fn stored_child(base: &str, relative: &Path, source: &Path) -> Result<String> {
    let mut components = Vec::new();
    if !base.is_empty() {
        components.extend(base.split('/').map(str::to_string));
    }
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                let text = part
                    .to_str()
                    .ok_or_else(|| anyhow!("input path {} is not valid UTF-8", source.display()))?;
                components.push(text.to_string());
            }
            Component::CurDir => {}
            _ => bail!(
                "input path {} has an unsupported relative component",
                source.display()
            ),
        }
    }
    Ok(components.join("/"))
}

#[allow(clippy::too_many_arguments)]
fn create_report(
    ctx: &TbxContext,
    args: &ArchiveCreateArgs,
    format: ArchiveFormat,
    entries: &[CreateEntry],
    warnings: &[String],
    excluded: usize,
    applied: bool,
    created: Option<(u64, String)>,
    error: Option<&str>,
) -> Result<()> {
    let files = entries.iter().filter(|entry| !entry.is_dir).count();
    let directories = entries.iter().filter(|entry| entry.is_dir).count();
    let bytes: u64 = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    for (index, entry) in entries.iter().enumerate() {
        let status = if applied { "added" } else { "planned" };
        let data = json!({
            "index": index,
            "path": entry.stored,
            "source": entry.source.display().to_string(),
            "kind": entry.kind(),
            "size": entry.size,
            "mode": mode_number(Some(entry.mode)),
            "mode_octal": mode_octal(Some(entry.mode)),
            "status": status,
        });
        if ctx.json {
            json_ok(&data);
        } else {
            ctx.say(&format!(
                "{:<8} {:<4} {:>10}  {}",
                status,
                entry.kind(),
                util::human_bytes(entry.size),
                entry.stored
            ));
        }
    }
    let mut errors = Vec::new();
    if let Some(error) = error {
        errors.push(error.to_string());
    }
    let summary = json!({
        "output": args.output.display().to_string(),
        "format": format.label(),
        "applied": applied,
        "entries": entries.len(),
        "files": files,
        "directories": directories,
        "bytes": bytes,
        "size": created.as_ref().map(|(size, _)| *size),
        "blake3": created.as_ref().map(|(_, hash)| hash.clone()),
        "encryption_recipient": args.encrypt_recipient,
        "age_encrypted": args.encrypt_recipient.is_some(),
        "excluded": excluded,
        "warnings": warnings,
    });
    let ok = errors.is_empty();
    if ctx.json {
        tbx_core::json::emit_json(&summary, ok, warnings, &errors);
    } else {
        for warning in warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        if let Some((size, hash)) = &created {
            ctx.say(&format!(
                "created {} ({}) with {} entries ({} files, {} directories), {}, blake3 {}{}",
                args.output.display(),
                format.label(),
                entries.len(),
                files,
                directories,
                util::human_bytes(*size),
                hash,
                args.encrypt_recipient
                    .as_ref()
                    .map(|recipient| format!(", encrypted for {recipient}"))
                    .unwrap_or_default()
            ));
        } else if let Some(error) = error {
            ctx.say(&format!("failed: {error}"));
        } else {
            ctx.say(&format!(
                "plan: {} entries ({} files, {} directories), {} input bytes, {} excluded; nothing written (pass --apply to create {})",
                entries.len(),
                files,
                directories,
                util::human_bytes(bytes),
                excluded,
                args.output.display()
            ));
        }
    }
    Ok(())
}

fn write_zip(path: &Path, entries: &[CreateEntry]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    for entry in entries {
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(if entry.is_dir {
                zip::CompressionMethod::Stored
            } else {
                zip::CompressionMethod::Deflated
            })
            .unix_permissions(entry.mode & 0o777);
        if let Some(modified) = zip_mtime(entry.mtime) {
            options = options.last_modified_time(modified);
        }
        if entry.is_dir {
            let name = format!("{}/", entry.stored);
            zip.add_directory(name, options)
                .with_context(|| format!("add directory {} to archive", entry.stored))?;
        } else {
            if entry.size >= u32::MAX as u64 {
                options = options.large_file(true);
            }
            zip.start_file(entry.stored.clone(), options)
                .with_context(|| format!("add file {} to archive", entry.stored))?;
            let file = File::open(&entry.source)
                .with_context(|| format!("open {}", entry.source.display()))?;
            let mut reader = ExactReader::new(file, entry.size);
            let copied = io::copy(&mut reader, &mut zip)
                .with_context(|| format!("compress {}", entry.source.display()))?;
            if copied != entry.size {
                bail!("file {} changed while archiving", entry.source.display());
            }
        }
    }
    let mut file = zip.finish().context("finish zip archive")?;
    file.flush().context("flush zip archive")?;
    Ok(())
}

fn write_tar_entries<W: Write>(writer: W, entries: &[CreateEntry]) -> Result<W> {
    let mut builder = tar::Builder::new(writer);
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(if entry.is_dir {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        });
        header.set_size(if entry.is_dir { 0 } else { entry.size });
        header.set_mode(entry.mode & 0o777);
        header.set_mtime(unix_mtime(entry.mtime));
        if entry.is_dir {
            let name = format!("{}/", entry.stored);
            builder
                .append_data(&mut header, name, io::empty())
                .with_context(|| format!("add directory {} to archive", entry.stored))?;
        } else {
            let file = File::open(&entry.source)
                .with_context(|| format!("open {}", entry.source.display()))?;
            let reader = ExactReader::new(file, entry.size);
            builder
                .append_data(&mut header, entry.stored.clone(), reader)
                .with_context(|| format!("add file {} to archive", entry.stored))?;
        }
    }
    builder.into_inner().context("finish tar archive")
}

fn write_tar_plain(path: &Path, entries: &[CreateEntry]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut file = write_tar_entries(file, entries)?;
    file.flush()
        .with_context(|| format!("flush {}", path.display()))?;
    Ok(())
}

fn write_tar_gz(path: &Path, entries: &[CreateEntry]) -> Result<()> {
    let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let encoder = GzEncoder::new(file, Compression::default());
    let encoder = write_tar_entries(encoder, entries)?;
    let mut file = encoder.finish().context("finish gzip stream")?;
    file.flush()
        .with_context(|| format!("flush {}", path.display()))?;
    Ok(())
}

fn write_archive(
    path: &Path,
    format: ArchiveFormat,
    entries: &[CreateEntry],
    tools: &ExternalTools,
) -> Result<()> {
    match format {
        ArchiveFormat::Zip => write_zip(path, entries),
        ArchiveFormat::Tar => write_tar_plain(path, entries),
        ArchiveFormat::TarGz => write_tar_gz(path, entries),
        ArchiveFormat::TarZst => {
            let zstd = tools.zstd.as_ref().ok_or_else(|| {
                anyhow!("zstd not found on PATH (needed to create tar.zst archives)")
            })?;
            let temp = TempDir::new("archive-zstd")?;
            let tar_path = temp.join("archive.tar");
            write_tar_plain(&tar_path, entries)?;
            let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
            let output = Command::new(zstd)
                .arg("-q")
                .arg("-c")
                .arg(&tar_path)
                .stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::piped())
                .output()
                .with_context(|| "run zstd to compress archive".to_string())?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!(
                    "zstd failed to compress archive ({}): {}",
                    output.status,
                    stderr.trim()
                );
            }
            Ok(())
        }
    }
}

fn apply_create(
    args: &ArchiveCreateArgs,
    format: ArchiveFormat,
    entries: &[CreateEntry],
    output: &Path,
    tools: &ExternalTools,
) -> Result<(u64, String)> {
    if format == ArchiveFormat::TarZst && tools.zstd.is_none() {
        bail!("zstd not found on PATH (needed to create tar.zst archives); install zstd");
    }
    if args.encrypt_recipient.is_some() && tools.age.is_none() {
        bail!("age not found on PATH (needed to encrypt archives); install age");
    }
    match fs::symlink_metadata(output) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                bail!("output {} is a directory", output.display());
            }
            if !args.overwrite {
                bail!(
                    "{} already exists (use --overwrite to replace it)",
                    output.display()
                );
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect output {}", output.display()))
        }
    }
    util::ensure_parent(output)?;
    let final_temp = util::sibling_temp_path(output);
    let mut guard = TempFileGuard::new(final_temp.clone());

    if let Some(recipient) = &args.encrypt_recipient {
        let age = tools
            .age
            .as_ref()
            .ok_or_else(|| anyhow!("age not found on PATH (needed to encrypt archives)"))?;
        let plain_dir = TempDir::new("archive-create")?;
        let plain = plain_dir.join(&format!("archive.{}", format.extension()));
        write_archive(&plain, format, entries, tools)?;
        let output_result = Command::new(age)
            .arg("-r")
            .arg(recipient)
            .arg("-o")
            .arg(&final_temp)
            .arg(&plain)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("run age to encrypt {}", plain.display()))?;
        if !output_result.status.success() {
            let stderr = String::from_utf8_lossy(&output_result.stderr);
            bail!(
                "age failed to encrypt archive ({}): {}",
                output_result.status,
                stderr.trim()
            );
        }
    } else {
        write_archive(&final_temp, format, entries, tools)?;
    }

    let size = fs::metadata(&final_temp)
        .with_context(|| format!("inspect {}", final_temp.display()))?
        .len();
    let hash = blake3_file(&final_temp)?;

    if !args.overwrite && fs::symlink_metadata(output).is_ok() {
        bail!(
            "{} already exists (use --overwrite to replace it)",
            output.display()
        );
    }
    #[allow(unused_mut)]
    let mut rename_result = fs::rename(&final_temp, output);
    #[cfg(not(unix))]
    if rename_result.is_err() && args.overwrite {
        if let Ok(meta) = fs::symlink_metadata(output) {
            if !meta.file_type().is_dir() {
                let _ = fs::remove_file(output);
                rename_result = fs::rename(&final_temp, output);
            }
        }
    }
    rename_result.with_context(|| format!("replace {}", output.display()))?;
    guard.disarm();
    Ok((size, hash))
}

fn create_command(args: &ArchiveCreateArgs, ctx: &TbxContext) -> Result<()> {
    if let Some(recipient) = &args.encrypt_recipient {
        validate_recipient(recipient)?;
    }
    let format = match args.format {
        Some(format) => ArchiveFormat::from(format),
        None => infer_create_format(&args.output)?,
    };
    let cwd = fs::canonicalize(std::env::current_dir().context("determine current directory")?)
        .context("resolve current directory")?;
    let output_abs = if args.output.is_absolute() {
        args.output.clone()
    } else {
        cwd.join(&args.output)
    };
    match fs::symlink_metadata(&output_abs) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                bail!("output {} is a directory", args.output.display());
            }
            if !args.overwrite {
                bail!(
                    "{} already exists (use --overwrite to replace it)",
                    args.output.display()
                );
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect output {}", args.output.display()))
        }
    }
    let output_canonical = fs::canonicalize(&output_abs).ok();
    let output_parent_canonical = output_abs
        .parent()
        .and_then(|parent| fs::canonicalize(parent).ok());
    let output_name = output_abs
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let temp_prefix = format!(".{output_name}.tbx-tmp-");
    let excludes = args
        .exclude
        .iter()
        .map(|pattern| {
            Regex::new(pattern).with_context(|| format!("invalid --exclude regex '{pattern}'"))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut warnings = Vec::new();
    let mut excluded = 0usize;
    let mut raw_entries: Vec<CreateEntry> = Vec::new();

    for input in &args.paths {
        let absolute = if input.is_absolute() {
            input.clone()
        } else {
            cwd.join(input)
        };
        let root_meta = fs::symlink_metadata(&absolute)
            .with_context(|| format!("inspect input {}", input.display()))?;
        if root_meta.file_type().is_symlink() {
            warnings.push(format!("skipping symlink input {}", input.display()));
            continue;
        }
        if !root_meta.is_file() && !root_meta.is_dir() {
            warnings.push(format!("skipping special input {}", input.display()));
            continue;
        }
        let canonical = fs::canonicalize(&absolute)
            .with_context(|| format!("resolve input {}", input.display()))?;
        if output_canonical.as_deref() == Some(canonical.as_path()) {
            bail!(
                "output path {} is also an input path",
                args.output.display()
            );
        }
        let base = stored_base(&canonical, &cwd)?;
        if !base.is_empty() {
            validate_stored_path(&base, &canonical)?;
        }
        if root_meta.is_file() {
            let stored = base;
            if stored.is_empty() {
                bail!("cannot determine a file name for input {}", input.display());
            }
            if excludes.iter().any(|regex| regex.is_match(&stored)) {
                excluded += 1;
                continue;
            }
            let components = validate_stored_path(&stored, &canonical)?;
            raw_entries.push(CreateEntry {
                source: canonical,
                stored: components.join("/"),
                components,
                is_dir: false,
                size: root_meta.len(),
                mode: unix_mode_of(&root_meta, false),
                mtime: root_meta.modified().ok(),
            });
            continue;
        }

        let excluded_cell = std::cell::Cell::new(0usize);
        let walker = WalkDir::new(&canonical)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                let relative = entry
                    .path()
                    .strip_prefix(&canonical)
                    .unwrap_or_else(|_| Path::new(""));
                let stored = match stored_child(&base, relative, entry.path()) {
                    Ok(stored) => stored,
                    Err(_) => return true,
                };
                if stored.is_empty() {
                    return true;
                }
                let matched = excludes.iter().any(|regex| regex.is_match(&stored));
                if matched {
                    excluded_cell.set(excluded_cell.get() + 1);
                }
                !matched
            });
        for item in walker {
            let walk_entry = item.with_context(|| format!("walk input {}", input.display()))?;
            let path = walk_entry.path().to_path_buf();
            if output_canonical.as_deref() == Some(path.as_path()) {
                continue;
            }
            if let (Some(parent), Some(output_parent)) =
                (path.parent(), output_parent_canonical.as_deref())
            {
                if parent == output_parent {
                    if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                        if name.starts_with(&temp_prefix) {
                            continue;
                        }
                    }
                }
            }
            let relative = path
                .strip_prefix(&canonical)
                .unwrap_or_else(|_| Path::new(""));
            let stored = stored_child(&base, relative, &path)?;
            if stored.is_empty() {
                continue;
            }
            let meta = fs::symlink_metadata(&path)
                .with_context(|| format!("inspect {}", path.display()))?;
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                warnings.push(format!("skipping symlink \"{stored}\""));
                continue;
            }
            if file_type.is_file() {
                let components = validate_stored_path(&stored, &path)?;
                raw_entries.push(CreateEntry {
                    source: path,
                    stored: components.join("/"),
                    components,
                    is_dir: false,
                    size: meta.len(),
                    mode: unix_mode_of(&meta, false),
                    mtime: meta.modified().ok(),
                });
            } else if file_type.is_dir() {
                let components = validate_stored_path(&stored, &path)?;
                raw_entries.push(CreateEntry {
                    source: path,
                    stored: components.join("/"),
                    components,
                    is_dir: true,
                    size: 0,
                    mode: unix_mode_of(&meta, true),
                    mtime: meta.modified().ok(),
                });
            } else {
                warnings.push(format!("skipping special file \"{stored}\""));
            }
        }
        excluded += excluded_cell.get();
    }

    if raw_entries.is_empty() {
        bail!(
            "no files or directories to archive{}",
            if excluded > 0 || !warnings.is_empty() {
                " (everything was excluded or skipped)"
            } else {
                ""
            }
        );
    }

    raw_entries.sort_by(|left, right| left.stored.cmp(&right.stored));
    let mut tracker = CollisionTracker::default();
    for entry in &raw_entries {
        let result = if entry.is_dir {
            tracker.add_dir(&entry.components)
        } else {
            tracker.add_file(&entry.components)
        };
        if let Err(reason) = result {
            bail!("cannot create archive: {reason}");
        }
    }

    let tools = external_tools();
    let will_apply = args.apply && !ctx.dry_run;
    if !will_apply {
        if format == ArchiveFormat::TarZst && tools.zstd.is_none() {
            warnings.push(
                "zstd not found on PATH; creating a tar.zst archive with --apply will fail"
                    .to_string(),
            );
        }
        if args.encrypt_recipient.is_some() && tools.age.is_none() {
            warnings.push("age not found on PATH; encrypting with --apply will fail".to_string());
        }
    }

    let mut created: Option<(u64, String)> = None;
    let mut apply_error: Option<String> = None;
    let applied = if will_apply {
        match apply_create(args, format, &raw_entries, &output_abs, &tools) {
            Ok(values) => {
                created = Some(values);
                true
            }
            Err(error) => {
                apply_error = Some(error.to_string());
                false
            }
        }
    } else {
        false
    };

    create_report(
        ctx,
        args,
        format,
        &raw_entries,
        &warnings,
        excluded,
        applied,
        created,
        apply_error.as_deref(),
    )?;

    if let Some(error) = apply_error {
        bail!("{error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::path::Path;

    fn extract_args(archive: &Path, output: &Path) -> ArchiveExtractArgs {
        ArchiveExtractArgs {
            archive: archive.to_path_buf(),
            output: output.to_path_buf(),
            strip_components: 0,
            overwrite: false,
            apply: false,
            verify: false,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_size: DEFAULT_MAX_SIZE.to_string(),
            max_total_size: DEFAULT_MAX_TOTAL_SIZE.to_string(),
            max_depth: DEFAULT_MAX_DEPTH,
            identity: None,
        }
    }

    fn base_verify_args(archive: &Path) -> ArchiveVerifyArgs {
        ArchiveVerifyArgs {
            archive: archive.to_path_buf(),
            checksums: false,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_size: DEFAULT_MAX_SIZE.to_string(),
            max_total_size: DEFAULT_MAX_TOTAL_SIZE.to_string(),
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }

    fn base_list_args(archive: &Path) -> ArchiveListArgs {
        ArchiveListArgs {
            archive: archive.to_path_buf(),
        }
    }

    fn create_args(output: &Path, paths: &[&Path]) -> ArchiveCreateArgs {
        ArchiveCreateArgs {
            paths: paths.iter().map(|path| path.to_path_buf()).collect(),
            output: output.to_path_buf(),
            format: None,
            exclude: Vec::new(),
            encrypt_recipient: None,
            overwrite: false,
            apply: false,
        }
    }

    fn error_text(result: Result<()>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    fn make_zip_with(path: &Path, entries: &[(&str, &[u8])], method: zip::CompressionMethod) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, data) in entries {
            let is_dir = name.ends_with('/');
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(if is_dir {
                    zip::CompressionMethod::Stored
                } else {
                    method
                })
                .unix_permissions(if is_dir { 0o755 } else { 0o644 });
            if is_dir {
                writer.add_directory(*name, options).unwrap();
            } else {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        make_zip_with(path, entries, zip::CompressionMethod::Deflated);
    }

    /// Rewrite the Unix mode in an existing zip entry's central directory record.
    fn patch_zip_entry_attrs(path: &Path, name: &str, mode: u32) {
        let mut bytes = fs::read(path).unwrap();
        let needle = name.as_bytes();
        let mut cursor = 0usize;
        while cursor + 46 <= bytes.len() {
            if &bytes[cursor..cursor + 4] == b"PK\x01\x02" {
                let name_len =
                    u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
                let name_start = cursor + 46;
                if name_start + name_len <= bytes.len()
                    && &bytes[name_start..name_start + name_len] == needle
                {
                    bytes[cursor + 5] = 3;
                    bytes[cursor + 38..cursor + 42].copy_from_slice(&(mode << 16).to_le_bytes());
                    fs::write(path, &bytes).unwrap();
                    return;
                }
            }
            cursor += 1;
        }
        panic!("zip entry {name} not found");
    }

    fn first_stored_data_offset(bytes: &[u8]) -> usize {
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
        30 + name_len + extra_len
    }

    fn add_tar_file<W: Write>(builder: &mut tar::Builder<W>, name: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, name, data).unwrap();
    }

    fn add_tar_dir<W: Write>(builder: &mut tar::Builder<W>, name: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        builder.append_data(&mut header, name, io::empty()).unwrap();
    }

    fn add_tar_symlink<W: Write>(builder: &mut tar::Builder<W>, name: &str, target: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name(target).unwrap();
        builder.append_data(&mut header, name, io::empty()).unwrap();
    }

    fn make_tar(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        for (name, data) in entries {
            if name.ends_with('/') {
                add_tar_dir(&mut builder, name);
            } else {
                add_tar_file(&mut builder, name, data);
            }
        }
        builder.finish().unwrap();
    }

    fn gzip_file(source: &Path, target: &Path) {
        let mut input = File::open(source).unwrap();
        let output = File::create(target).unwrap();
        let mut encoder = flate2::write::GzEncoder::new(output, flate2::Compression::default());
        io::copy(&mut input, &mut encoder).unwrap();
        encoder.finish().unwrap();
    }

    fn write_file_tree(root: &Path) {
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("a.txt"), b"alpha").unwrap();
        fs::write(root.join("sub/b.txt"), b"beta").unwrap();
    }

    #[test]
    fn size_parsing_and_safety_helpers() {
        assert_eq!(parse_size("0").unwrap(), 0);
        assert_eq!(parse_size("512").unwrap(), 512);
        assert_eq!(parse_size("10M").unwrap(), 10 * 1024 * 1024);
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("1.5K").unwrap(), 1536);
        assert!(parse_size("wat").is_err());

        assert_eq!(normalize_entry_path("a/b.txt").unwrap(), vec!["a", "b.txt"]);
        assert_eq!(
            normalize_entry_path("a\\b.txt").unwrap(),
            vec!["a", "b.txt"]
        );
        for bad in [
            "../evil",
            "a/../../evil",
            "/abs",
            "C:\\evil",
            "a\\..\\evil",
            "a\0b",
        ] {
            assert!(normalize_entry_path(bad).is_err(), "{bad}");
        }

        assert!(!exceeds_ratio(10 * 1024 * 1024, 0));
        assert!(exceeds_ratio(10 * 1024 * 1024 + 1, 0));
        assert!(exceeds_ratio(
            100 * 1024 * 1024 + 10 * 1024 * 1024 + 1,
            1024 * 1024
        ));
    }

    #[test]
    fn extract_preview_then_apply_zip() {
        let dir = tmpdir("archive-zip-basic");
        let zip = dir.join("data.zip");
        make_zip(
            &zip,
            &[
                ("top/", b""),
                ("top/a.txt", b"alpha"),
                ("top/sub/b.txt", b"beta"),
            ],
        );
        let output = dir.join("out");

        let mut args = extract_args(&zip, &output);
        extract_command(&args, &test_ctx()).unwrap();
        assert!(
            !output.exists(),
            "preview must not create the output directory"
        );

        args.apply = true;
        args.verify = true;
        extract_command(&args, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("top/a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(output.join("top/sub/b.txt")).unwrap(), b"beta");

        verify_command(&base_verify_args(&zip), &test_ctx()).unwrap();
        list_command(&base_list_args(&zip), &test_ctx()).unwrap();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_strip_components() {
        let dir = tmpdir("archive-strip");
        let zip = dir.join("strip.zip");
        make_zip(&zip, &[("top/a.txt", b"alpha"), ("top/sub/b.txt", b"beta")]);
        let output = dir.join("out");
        let mut args = extract_args(&zip, &output);
        args.apply = true;
        args.strip_components = 1;
        extract_command(&args, &test_ctx()).unwrap();
        assert!(output.join("a.txt").exists());
        assert!(output.join("sub/b.txt").exists());
        assert!(!output.join("top").exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_rejects_unsafe_zip_names() {
        let dir = tmpdir("archive-unsafe-zip");
        for (index, name) in ["../evil.txt", "..\\evil.txt", "/abs.txt", "C:\\evil.txt"]
            .iter()
            .enumerate()
        {
            let zip = dir.join(format!("unsafe-{index}.zip"));
            make_zip(&zip, &[(name, b"owned")]);
            let output = dir.join(format!("out-{index}"));
            let mut args = extract_args(&zip, &output);
            args.apply = true;
            let text = error_text(extract_command(&args, &test_ctx()));
            assert!(text.contains("archive refused"), "{name}: {text}");
            assert!(!output.exists(), "{name} must not create output");
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_rejects_symlink_entries() {
        let dir = tmpdir("archive-symlink-entries");
        let zip = dir.join("link.zip");
        make_zip(&zip, &[("payload.txt", b"x"), ("link.txt", b"target")]);
        patch_zip_entry_attrs(&zip, "link.txt", 0o120777);
        let output = dir.join("out");
        let mut args = extract_args(&zip, &output);
        args.apply = true;
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("archive refused"), "{text}");
        assert!(text.contains("symbolic link"), "{text}");
        assert!(!output.exists());

        let tar_path = dir.join("link.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        add_tar_file(&mut builder, "payload.txt", b"x");
        add_tar_symlink(&mut builder, "link.txt", "/etc/hosts");
        builder.finish().unwrap();
        let output_tar = dir.join("out-tar");
        let mut tar_args = extract_args(&tar_path, &output_tar);
        tar_args.apply = true;
        let tar_text = error_text(extract_command(&tar_args, &test_ctx()));
        assert!(tar_text.contains("archive refused"), "{tar_text}");
        assert!(tar_text.contains("symbolic link"), "{tar_text}");
        assert!(!output_tar.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_respects_overwrite() {
        let dir = tmpdir("archive-overwrite");
        let zip = dir.join("data.zip");
        make_zip(&zip, &[("a.txt", b"new")]);
        let output = dir.join("out");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("a.txt"), b"old").unwrap();

        let mut args = extract_args(&zip, &output);
        args.apply = true;
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("archive refused"), "{text}");
        assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"old");

        args.overwrite = true;
        extract_command(&args, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"new");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_enforces_limits_and_ratio() {
        let dir = tmpdir("archive-limits");

        let big = dir.join("big.zip");
        let big_data = vec![7u8; 200];
        make_zip(&big, &[("big.bin", big_data.as_slice())]);
        let mut args = extract_args(&big, &dir.join("out-size"));
        args.apply = true;
        args.max_size = "100".to_string();
        assert!(
            error_text(extract_command(&args, &test_ctx())).contains("archive refused"),
            "max-size must refuse the archive"
        );
        assert!(!dir.join("out-size").exists());

        let many = dir.join("many.zip");
        make_zip(&many, &[("a", b"a"), ("b", b"b"), ("c", b"c")]);
        let mut args = extract_args(&many, &dir.join("out-entries"));
        args.max_entries = 2;
        assert!(extract_command(&args, &test_ctx()).is_err());
        assert!(!dir.join("out-entries").exists());

        let deep = dir.join("deep.zip");
        make_zip(&deep, &[("a/b/c.txt", b"c")]);
        let mut args = extract_args(&deep, &dir.join("out-depth"));
        args.max_depth = 2;
        assert!(
            error_text(extract_command(&args, &test_ctx())).contains("archive refused"),
            "max-depth must refuse the archive"
        );
        assert!(!dir.join("out-depth").exists());

        let total = dir.join("total.zip");
        make_zip(
            &total,
            &[("one.bin", &[1u8; 100]), ("two.bin", &[2u8; 100])],
        );
        let mut args = extract_args(&total, &dir.join("out-total"));
        args.max_total_size = "150".to_string();
        assert!(extract_command(&args, &test_ctx()).is_err());
        assert!(!dir.join("out-total").exists());

        let ratio = dir.join("ratio.zip");
        let zeros = vec![0u8; 16 * 1024 * 1024];
        make_zip(&ratio, &[("zeros.bin", zeros.as_slice())]);
        let args = extract_args(&ratio, &dir.join("out-ratio"));
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("compression ratio"), "{text}");
        assert!(!dir.join("out-ratio").exists());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_rejects_path_collisions() {
        let dir = tmpdir("archive-collisions");
        let zip = dir.join("collide.zip");
        make_zip(&zip, &[("a", b"file"), ("a/b.txt", b"nested")]);
        let output = dir.join("out");
        let mut args = extract_args(&zip, &output);
        args.apply = true;
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("archive refused"), "{text}");
        assert!(!output.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn extract_refuses_symlink_destination() {
        use std::os::unix::fs::symlink;

        let dir = tmpdir("archive-dest-symlink");
        let zip = dir.join("data.zip");
        make_zip(&zip, &[("sub/file.txt", b"payload")]);
        let output = dir.join("out");
        let outside = dir.join("outside");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, output.join("sub")).unwrap();
        let mut args = extract_args(&zip, &output);
        args.apply = true;
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("archive refused"), "{text}");
        assert!(
            !outside.join("file.txt").exists(),
            "symlink escape must not write outside the output directory"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tar_and_tar_gz_roundtrip_checks() {
        let dir = tmpdir("archive-tar");
        let tar_path = dir.join("data.tar");
        make_tar(
            &tar_path,
            &[("a.txt", b"alpha"), ("dir/", b""), ("dir/b.txt", b"beta")],
        );
        verify_command(&base_verify_args(&tar_path), &test_ctx()).unwrap();
        list_command(&base_list_args(&tar_path), &test_ctx()).unwrap();

        let gz_path = dir.join("data.tar.gz");
        gzip_file(&tar_path, &gz_path);
        verify_command(&base_verify_args(&gz_path), &test_ctx()).unwrap();
        list_command(&base_list_args(&gz_path), &test_ctx()).unwrap();

        let output = dir.join("out");
        let mut args = extract_args(&gz_path, &output);
        args.apply = true;
        extract_command(&args, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(output.join("dir/b.txt")).unwrap(), b"beta");
        assert!(output.join("dir").is_dir());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn verify_detects_corrupted_zip() {
        let dir = tmpdir("archive-crc");
        let zip = dir.join("data.zip");
        let data = vec![b'a'; 64];
        make_zip_with(
            &zip,
            &[("data.txt", data.as_slice())],
            zip::CompressionMethod::Stored,
        );
        verify_command(&base_verify_args(&zip), &test_ctx()).unwrap();

        let mut bytes = fs::read(&zip).unwrap();
        let offset = first_stored_data_offset(&bytes);
        bytes[offset] ^= 0xFF;
        fs::write(&zip, &bytes).unwrap();
        let text = error_text(verify_command(&base_verify_args(&zip), &test_ctx()));
        assert!(text.contains("archive verification failed"), "{text}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn verify_with_checksum_manifests() {
        let dir = tmpdir("archive-checksums");
        let data = b"checksum me";
        let hash = blake3::hash(data).to_hex().to_string();
        let manifest = format!("{hash}  data.txt\n");

        let good = dir.join("good.zip");
        make_zip(
            &good,
            &[("data.txt", data), ("CHECKSUMS", manifest.as_bytes())],
        );
        let mut args = base_verify_args(&good);
        args.checksums = true;
        verify_command(&args, &test_ctx()).unwrap();

        let json_manifest = format!("{{\"files\":{{\"data.txt\":\"{hash}\"}}}}");
        let good_json = dir.join("good-json.zip");
        make_zip(
            &good_json,
            &[
                ("data.txt", data),
                ("checksums.json", json_manifest.as_bytes()),
            ],
        );
        let mut args = base_verify_args(&good_json);
        args.checksums = true;
        verify_command(&args, &test_ctx()).unwrap();

        let bad = dir.join("bad.zip");
        let wrong = format!("{}  data.txt\n", "0".repeat(64));
        make_zip(&bad, &[("data.txt", data), ("CHECKSUMS", wrong.as_bytes())]);
        let mut args = base_verify_args(&bad);
        args.checksums = true;
        let text = error_text(verify_command(&args, &test_ctx()));
        assert!(text.contains("archive verification failed"), "{text}");

        let plain = dir.join("plain.zip");
        make_zip(&plain, &[("data.txt", data)]);
        let mut args = base_verify_args(&plain);
        args.checksums = true;
        verify_command(&args, &test_ctx()).unwrap();

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn create_zip_roundtrip_preview_and_overwrite() {
        let dir = tmpdir("archive-create-zip");
        let src = dir.join("src");
        write_file_tree(&src);
        let zip = dir.join("out.zip");

        let mut preview = create_args(&zip, &[&src]);
        create_command(&preview, &test_ctx()).unwrap();
        assert!(!zip.exists(), "create preview must not write the archive");

        preview.apply = true;
        create_command(&preview, &test_ctx()).unwrap();
        assert!(zip.exists());
        verify_command(&base_verify_args(&zip), &test_ctx()).unwrap();

        let output = dir.join("out");
        let mut extract = extract_args(&zip, &output);
        extract.apply = true;
        extract_command(&extract, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("src/a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(output.join("src/sub/b.txt")).unwrap(), b"beta");
        assert!(output.join("src/empty").is_dir());

        let mut again = create_args(&zip, &[&src]);
        again.apply = true;
        let text = error_text(create_command(&again, &test_ctx()));
        assert!(text.contains("already exists"), "{text}");
        again.overwrite = true;
        create_command(&again, &test_ctx()).unwrap();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn create_tar_gz_skips_symlinks_and_honors_excludes() {
        let dir = tmpdir("archive-create-filters");
        let src = dir.join("src");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        fs::write(src.join("secret.txt"), b"secret").unwrap();
        fs::write(src.join("nested/keep2.txt"), b"keep2").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("keep.txt", src.join("link.txt")).unwrap();

        let archive = dir.join("out.tar.gz");
        let mut args = create_args(&archive, &[&src]);
        args.apply = true;
        args.exclude = vec!["secret".to_string()];
        create_command(&args, &test_ctx()).unwrap();
        verify_command(&base_verify_args(&archive), &test_ctx()).unwrap();

        let output = dir.join("out");
        let mut extract = extract_args(&archive, &output);
        extract.apply = true;
        extract_command(&extract, &test_ctx()).unwrap();
        assert!(output.join("src/keep.txt").exists());
        assert!(!output.join("src/secret.txt").exists());
        assert!(output.join("src/nested/keep2.txt").exists());
        #[cfg(unix)]
        assert!(fs::symlink_metadata(output.join("src/link.txt")).is_err());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tar_zst_roundtrip_or_clear_error() {
        let dir = tmpdir("archive-zst");
        let src = dir.join("input.txt");
        fs::write(&src, b"zstd payload").unwrap();
        let archive = dir.join("out.tar.zst");
        let mut args = create_args(&archive, &[&src]);
        args.apply = true;

        if util::which("zstd").is_none() {
            let text = error_text(create_command(&args, &test_ctx()));
            assert!(text.contains("zstd not found"), "{text}");
            return;
        }

        create_command(&args, &test_ctx()).unwrap();
        verify_command(&base_verify_args(&archive), &test_ctx()).unwrap();
        list_command(&base_list_args(&archive), &test_ctx()).unwrap();
        let output = dir.join("out");
        let mut extract = extract_args(&archive, &output);
        extract.apply = true;
        extract_command(&extract, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("input.txt")).unwrap(), b"zstd payload");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn age_archives_require_age_when_missing() {
        if util::which("age").is_some() {
            return;
        }
        let dir = tmpdir("archive-age");
        let archive = dir.join("secret.age");
        let mut bytes = b"age-encryption.org/v1\n".to_vec();
        bytes.extend_from_slice(b"not a real ciphertext");
        fs::write(&archive, &bytes).unwrap();
        let identity = dir.join("identity.txt");
        fs::write(&identity, b"AGE-SECRET-KEY-1TEST").unwrap();

        let mut args = extract_args(&archive, &dir.join("out"));
        args.apply = true;
        args.identity = Some(identity);
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("age not found on PATH"), "{text}");
        assert!(!dir.join("out").exists());

        let mut no_identity = extract_args(&archive, &dir.join("out-no-id"));
        no_identity.apply = true;
        let text = error_text(extract_command(&no_identity, &test_ctx()));
        assert!(text.contains("--identity"), "{text}");

        let src = dir.join("plain.txt");
        fs::write(&src, b"plain").unwrap();
        let mut preview = create_args(&dir.join("preview.zip.age"), &[&src]);
        preview.encrypt_recipient = Some("age1example".to_string());
        create_command(&preview, &test_ctx()).unwrap();
        assert!(!dir.join("preview.zip.age").exists());

        let mut create = create_args(&dir.join("out.zip.age"), &[&src]);
        create.apply = true;
        create.encrypt_recipient = Some("age1example".to_string());
        let text = error_text(create_command(&create, &test_ctx()));
        assert!(text.contains("age not found on PATH"), "{text}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn create_reports_written_archive_hash() {
        let dir = tmpdir("archive-create-hash");
        let src = dir.join("file.txt");
        fs::write(&src, b"hash me").unwrap();
        let archive = dir.join("out.zip");
        let meta = fs::metadata(&src).unwrap();
        let entry = CreateEntry {
            source: src.clone(),
            stored: "file.txt".to_string(),
            components: vec!["file.txt".to_string()],
            is_dir: false,
            size: meta.len(),
            mode: unix_mode_of(&meta, false),
            mtime: meta.modified().ok(),
        };
        let mut args = create_args(&archive, &[&src]);
        args.apply = true;
        let tools = external_tools();
        let (size, hash) =
            apply_create(&args, ArchiveFormat::Zip, &[entry], &archive, &tools).unwrap();
        let bytes = fs::read(&archive).unwrap();
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(hash, blake3::hash(&bytes).to_hex().to_string());
        verify_command(&base_verify_args(&archive), &test_ctx()).unwrap();

        let output = dir.join("out");
        let mut extract = extract_args(&archive, &output);
        extract.apply = true;
        extract_command(&extract, &test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("file.txt")).unwrap(), b"hash me");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn list_marks_unsafe_paths_and_collisions() {
        let dir = tmpdir("archive-list-unsafe");
        let zip = dir.join("odd.zip");
        make_zip(
            &zip,
            &[
                ("../evil.txt", b"evil"),
                ("ok.txt", b"fine"),
                ("dir/file.txt", b"nested"),
                ("dir", b"file-collides-with-dir"),
            ],
        );
        let archive = prepare_archive(&zip, None, false).unwrap();
        let (entries, issues) = collect_list_entries(&archive).unwrap();
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0]["unsafe"], serde_json::json!(true));
        assert_eq!(entries[1]["safe"], serde_json::json!(true));
        assert_eq!(entries[2]["safe"], serde_json::json!(true));
        assert_eq!(entries[3]["unsafe"], serde_json::json!(true));

        // Unsafe entries are reported, but listing itself still succeeds.
        list_command(&base_list_args(&zip), &test_ctx()).unwrap();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn extract_rejects_tar_hardlinks() {
        let dir = tmpdir("archive-hardlink");
        let tar_path = dir.join("links.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        add_tar_file(&mut builder, "target.txt", b"data");
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_mode(0o644);
        header.set_link_name("target.txt").unwrap();
        builder
            .append_data(&mut header, "link.txt", io::empty())
            .unwrap();
        builder.finish().unwrap();

        let output = dir.join("out");
        let mut args = extract_args(&tar_path, &output);
        args.apply = true;
        let text = error_text(extract_command(&args, &test_ctx()));
        assert!(text.contains("archive refused"), "{text}");
        assert!(text.contains("hard links"), "{text}");
        assert!(!output.exists());
        fs::remove_dir_all(&dir).ok();
    }
}
