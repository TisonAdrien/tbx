//! `tbx checksum`: create, verify and audit checksum manifests.
//!
//! * `create` writes either a GNU `sha256sum`-compatible text manifest or a
//!   BLAKE3 JSON manifest. Both use paths relative to the manifest's directory
//!   and sorted entries so runs are reproducible.
//! * `verify` re-hashes every entry and reports per-file `ok` / `mismatch` /
//!   `missing` status (plus `error` for unreadable files) before failing.
//! * `audit` either prints an inventory (`path`, `size`, `hash`) or compares the
//!   current tree with a manifest (`unchanged` / `modified` / `missing` / `new`).
//!
//! Symlinks are never followed when they point at directories; file symlinks
//! are recorded explicitly in BLAKE3 manifests (`type: "symlink"`, `target`). A
//! GNU sha256sum manifest cannot represent symlinks, so those are skipped with a
//! warning.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};
use rayon::prelude::*;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tbx_core::json::emit_json;
use tbx_core::{json_error, Context, Tool};
use walkdir::WalkDir;

use crate::util::{check_output, human_bytes, write_atomic};

/// Supported hash algorithms.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumAlgo {
    Blake3,
    Sha256,
}

impl ChecksumAlgo {
    pub fn as_str(self) -> &'static str {
        match self {
            ChecksumAlgo::Blake3 => "blake3",
            ChecksumAlgo::Sha256 => "sha256",
        }
    }

    /// File name conventionally used for this algorithm's manifest.
    pub fn default_manifest_name(self) -> &'static str {
        match self {
            ChecksumAlgo::Blake3 => "CHECKSUMS",
            ChecksumAlgo::Sha256 => "SHA256SUMS",
        }
    }
}

/// `tbx checksum` subcommands.
#[derive(Subcommand, Debug, Clone)]
pub enum ChecksumCmd {
    /// Create a checksum manifest
    Create(ChecksumCreateArgs),
    /// Verify files against a manifest
    Verify(ChecksumVerifyArgs),
    /// Audit files, optionally comparing them with a manifest
    Audit(ChecksumAuditArgs),
}

/// Create a checksum manifest.
#[derive(Args, Debug, Clone)]
pub struct ChecksumCreateArgs {
    /// Files or directories to hash
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,

    /// Hash algorithm
    #[arg(long, value_enum, default_value = "blake3")]
    pub algo: ChecksumAlgo,

    /// Manifest file to write
    #[arg(short, long, default_value = "CHECKSUMS", value_name = "FILE")]
    pub output: PathBuf,

    /// Descend into directories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Write the manifest (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite an existing manifest
    #[arg(long)]
    pub overwrite: bool,
}

/// Verify files against a manifest.
#[derive(Args, Debug, Clone)]
pub struct ChecksumVerifyArgs {
    /// Manifest file (GNU sha256sum text or BLAKE3 JSON); the algorithm is auto-detected
    #[arg(value_name = "MANIFEST")]
    pub manifest: PathBuf,

    /// Resolve entry paths under this directory instead of the manifest location
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// Audit files or compare them with a manifest.
#[derive(Args, Debug, Clone)]
pub struct ChecksumAuditArgs {
    /// Files or directories to audit (directories are scanned recursively)
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,

    /// Compare against this manifest instead of reporting an inventory
    #[arg(long, value_name = "FILE")]
    pub manifest: Option<PathBuf>,

    /// Resolve paths under this directory (default: the manifest location or current directory)
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Hash algorithm for inventory mode (ignored with --manifest)
    #[arg(long, value_enum, default_value = "blake3")]
    pub algo: ChecksumAlgo,
}

/// `tbx checksum` implementation.
#[derive(Debug, Clone)]
pub struct ChecksumTool {
    pub cmd: ChecksumCmd,
}

impl Tool for ChecksumTool {
    fn name(&self) -> &'static str {
        "checksum"
    }

    fn description(&self) -> &'static str {
        "Create, verify and audit checksum manifests"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            ChecksumCmd::Create(args) => run_create(args, ctx),
            ChecksumCmd::Verify(args) => run_verify(args, ctx),
            ChecksumCmd::Audit(args) => run_audit(args, ctx),
        }
    }
}

/// Hash of a file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigest {
    pub size: u64,
    pub hash: String,
}

/// Streaming hash implementation shared by files, bytes and symlink targets.
enum Hasher {
    Blake3(Box<blake3::Hasher>),
    Sha256(Sha256),
}

impl Hasher {
    fn new(algo: ChecksumAlgo) -> Self {
        match algo {
            ChecksumAlgo::Blake3 => Hasher::Blake3(Box::new(blake3::Hasher::new())),
            ChecksumAlgo::Sha256 => Hasher::Sha256(Sha256::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Blake3(hasher) => {
                hasher.update(bytes);
            }
            Hasher::Sha256(hasher) => {
                hasher.update(bytes);
            }
        }
    }

    fn finish_hex(self) -> String {
        match self {
            Hasher::Blake3(hasher) => hasher.finalize().to_hex().to_string(),
            Hasher::Sha256(hasher) => hex::encode(hasher.finalize()),
        }
    }
}

/// Hash an in-memory byte slice.
pub fn hash_bytes(algo: ChecksumAlgo, bytes: &[u8]) -> String {
    let mut hasher = Hasher::new(algo);
    hasher.update(bytes);
    hasher.finish_hex()
}

/// Hash a regular file in fixed-size chunks (never loads the whole file).
pub fn hash_file(algo: ChecksumAlgo, path: &Path) -> Result<FileDigest> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut hasher = Hasher::new(algo);
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("read {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok(FileDigest {
        size,
        hash: hasher.finish_hex(),
    })
}

/// Kind of manifest entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Symlink { target: String },
}

/// One entry of a checksum manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Manifest-relative path using `/` separators.
    pub path: String,
    pub size: Option<u64>,
    pub hash: String,
    pub kind: EntryKind,
}

impl ManifestEntry {
    fn json_value(&self) -> Value {
        let kind = match &self.kind {
            EntryKind::File => "file",
            EntryKind::Symlink { .. } => "symlink",
        };
        let mut value = json!({
            "type": kind,
            "hash": self.hash,
            "size": match self.size {
                Some(size) => json!(size),
                None => Value::Null,
            },
        });
        if let EntryKind::Symlink { target } = &self.kind {
            value["target"] = json!(target);
        }
        value
    }
}

/// A parsed checksum manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksumManifest {
    pub algo: ChecksumAlgo,
    pub version: u32,
    /// Directory (relative to the manifest, unless absolute) that entry paths
    /// are relative to. Manifests created here always use `"."`.
    pub root: String,
    pub entries: Vec<ManifestEntry>,
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn manifest_path_is_relative(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    // Reject Windows drive paths such as `C:/...`.
    if path.len() >= 2 && path.as_bytes()[1] == b':' {
        return false;
    }
    true
}

fn validate_hash(hash: &str, context: &str) -> Result<String> {
    let hash = hash.trim().to_ascii_lowercase();
    if !is_hex64(&hash) {
        bail!("{context}: hash must be 64 hexadecimal characters");
    }
    Ok(hash)
}

fn escape_gnu_path(path: &str) -> String {
    path.replace('\\', "\\\\").replace('\n', "\\n")
}

fn gnu_path_needs_escape(path: &str) -> bool {
    path.contains('\\') || path.contains('\n')
}

fn unescape_gnu_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Render a manifest to its textual/JSON form. Entries are sorted by path.
pub fn render_manifest(manifest: &ChecksumManifest) -> Result<String> {
    let mut entries: Vec<&ManifestEntry> = manifest.entries.iter().collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));

    match manifest.algo {
        ChecksumAlgo::Sha256 => {
            let mut out = String::new();
            for entry in entries {
                if !matches!(entry.kind, EntryKind::File) {
                    bail!(
                        "sha256 manifests cannot record symlinks (entry '{}'); use --algo blake3",
                        entry.path
                    );
                }
                let escaped = gnu_path_needs_escape(&entry.path);
                if escaped {
                    out.push('\\');
                }
                out.push_str(&entry.hash.to_ascii_lowercase());
                out.push_str("  ");
                out.push_str(&escape_gnu_path(&entry.path));
                out.push('\n');
            }
            Ok(out)
        }
        ChecksumAlgo::Blake3 => {
            let entries: Vec<Value> = entries
                .iter()
                .map(|entry| {
                    let mut value = Map::new();
                    value.insert("path".to_string(), json!(entry.path));
                    value.insert(
                        "size".to_string(),
                        match entry.size {
                            Some(size) => json!(size),
                            None => Value::Null,
                        },
                    );
                    value.insert("hash".to_string(), json!(entry.hash.to_ascii_lowercase()));
                    if let EntryKind::Symlink { target } = &entry.kind {
                        value.insert("type".to_string(), json!("symlink"));
                        value.insert("target".to_string(), json!(target));
                    }
                    Value::Object(value)
                })
                .collect();
            let document = json!({
                "version": manifest.version,
                "algo": manifest.algo.as_str(),
                "root": manifest.root,
                "entries": entries,
            });
            let mut rendered = serde_json::to_string_pretty(&document)?;
            rendered.push('\n');
            Ok(rendered)
        }
    }
}

/// Parse a manifest, detecting the format from its content.
///
/// Text manifests are GNU `sha256sum` compatible (`HEX  relative/path` lines);
/// JSON manifests must declare `algo: "blake3"`.
pub fn parse_manifest(text: &str) -> Result<ChecksumManifest> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let trimmed = text.trim_start_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() {
        bail!("manifest is empty");
    }
    if trimmed.starts_with('{') {
        parse_blake3_manifest(text)
    } else {
        parse_sha256_manifest(text)
    }
}

fn parse_blake3_manifest(text: &str) -> Result<ChecksumManifest> {
    let value: Value = serde_json::from_str(text).context("parse blake3 JSON manifest")?;
    let object = value
        .as_object()
        .ok_or_else(|| anyhow!("blake3 manifest must be a JSON object"))?;
    let algo = object
        .get("algo")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("blake3 manifest is missing \"algo\""))?;
    if !algo.eq_ignore_ascii_case("blake3") {
        bail!("unsupported manifest algorithm '{algo}' (expected \"blake3\")");
    }
    let version = object.get("version").and_then(Value::as_u64).unwrap_or(1);
    if version != 1 {
        bail!("unsupported blake3 manifest version {version} (expected 1)");
    }
    let root = match object.get("root") {
        None | Some(Value::Null) => ".".to_string(),
        Some(Value::String(root)) => root.clone(),
        Some(_) => bail!("\"root\" must be a string"),
    };
    let raw_entries = object
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("blake3 manifest is missing the \"entries\" array"))?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for (index, raw) in raw_entries.iter().enumerate() {
        let entry = raw
            .as_object()
            .ok_or_else(|| anyhow!("entry {index} must be a JSON object"))?;
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("entry {index} is missing \"path\""))?
            .to_string();
        if !manifest_path_is_relative(&path) {
            bail!("entry {index}: path must be relative, got '{path}'");
        }
        let hash = validate_hash(
            entry
                .get("hash")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("entry {index} is missing \"hash\""))?,
            &format!("entry {index} ({path})"),
        )?;
        let size = match entry.get("size") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                anyhow!("entry {index}: \"size\" must be a non-negative integer")
            })?),
        };
        let kind = match entry.get("type").and_then(Value::as_str) {
            None | Some("file") => EntryKind::File,
            Some("symlink") => {
                let target = entry
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("entry {index}: symlink entries require \"target\""))?
                    .to_string();
                EntryKind::Symlink { target }
            }
            Some(other) => bail!("entry {index}: unknown entry type '{other}'"),
        };
        entries.push(ManifestEntry {
            path,
            size,
            hash,
            kind,
        });
    }
    Ok(ChecksumManifest {
        algo: ChecksumAlgo::Blake3,
        version: version as u32,
        root,
        entries,
    })
}

fn parse_sha256_manifest(text: &str) -> Result<ChecksumManifest> {
    let mut entries = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line_number = index + 1;
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (escaped, rest) = match line.strip_prefix('\\') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        if rest.len() < 64 + 2 {
            bail!("line {line_number}: malformed sha256 sum line");
        }
        let hash_part = &rest[..64];
        if !is_hex64(hash_part) {
            bail!("line {line_number}: first field is not a 64-character hex digest");
        }
        let rest = &rest[64..];
        let raw_path = if let Some(path) = rest.strip_prefix("  ") {
            path
        } else if let Some(path) = rest.strip_prefix(" *") {
            path
        } else {
            bail!("line {line_number}: expected \"<hash>  <path>\" (or \"<hash> *<path>\")");
        };
        if raw_path.is_empty() {
            bail!("line {line_number}: empty path");
        }
        let path = if escaped {
            unescape_gnu_path(raw_path)
        } else {
            raw_path.to_string()
        };
        if !manifest_path_is_relative(&path) {
            bail!("line {line_number}: path must be relative, got '{path}'");
        }
        entries.push(ManifestEntry {
            path,
            size: None,
            hash: hash_part.to_ascii_lowercase(),
            kind: EntryKind::File,
        });
    }
    if entries.is_empty() {
        bail!("sha256 manifest has no entries");
    }
    Ok(ChecksumManifest {
        algo: ChecksumAlgo::Sha256,
        version: 1,
        root: ".".to_string(),
        entries,
    })
}

/// Lexically normalize a path to an absolute path (without resolving symlinks).
pub fn clean_absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let absolute = joined.is_absolute();
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !absolute {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Express `target` relative to `base`, using `/` separators. Returns an empty
/// string when the two paths are equal.
pub fn relative_manifest_path(base: &Path, target: &Path) -> Result<String> {
    let base = clean_absolute(base);
    let target = clean_absolute(target);
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();
    let mut common = 0usize;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        bail!(
            "cannot express {} relative to {}",
            target.display(),
            base.display()
        );
    }
    let mut parts: Vec<String> = Vec::new();
    for component in &base_parts[common..] {
        match component {
            Component::Normal(_) => parts.push("..".to_string()),
            Component::CurDir | Component::ParentDir => {}
            _ => bail!(
                "cannot express {} relative to {}",
                target.display(),
                base.display()
            ),
        }
    }
    for component in &target_parts[common..] {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => bail!(
                "cannot express {} relative to {}",
                target.display(),
                base.display()
            ),
        }
    }
    Ok(parts.join("/"))
}

/// Resolve the base directory entries should be checked against.
///
/// `root_override` (from `--root`) wins; otherwise a relative manifest `root`
/// is resolved against the manifest's directory.
pub fn manifest_base(manifest_path: &Path, root: &str, root_override: Option<&Path>) -> PathBuf {
    if let Some(root) = root_override {
        return clean_absolute(root);
    }
    let parent = clean_absolute(manifest_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if root.is_empty() || root == "." {
        parent
    } else {
        clean_absolute(&parent.join(root))
    }
}

/// One file (or file symlink) found by `create` or `audit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// Path relative to the manifest base, using `/` separators.
    pub path: String,
    pub absolute: PathBuf,
    pub kind: EntryKind,
}

fn symlink_kind(path: &Path) -> Result<EntryKind> {
    let target = fs::read_link(path).with_context(|| format!("read symlink {}", path.display()))?;
    Ok(EntryKind::Symlink {
        target: target.to_string_lossy().to_string(),
    })
}

/// Discover files below `paths`, computing manifest-relative paths.
///
/// Directory symlinks are skipped (never followed) and reported through
/// `warnings`. `skip`, when given, is an absolute path that is never included
/// (used for the manifest being written or audited).
pub fn collect_checksum_files(
    paths: &[PathBuf],
    base: &Path,
    recursive: bool,
    skip: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Result<Vec<ScannedFile>> {
    let base = clean_absolute(base);
    let skip = skip.map(clean_absolute);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut found: Vec<ScannedFile> = Vec::new();

    let mut push = |absolute: &Path, kind: EntryKind| -> Result<()> {
        let key = clean_absolute(absolute);
        if let Some(skip) = &skip {
            if &key == skip {
                return Ok(());
            }
        }
        if !seen.insert(key) {
            return Ok(());
        }
        let path = relative_manifest_path(&base, absolute)?;
        found.push(ScannedFile {
            path,
            absolute: absolute.to_path_buf(),
            kind,
        });
        Ok(())
    };

    for input in paths {
        let metadata = fs::symlink_metadata(input).with_context(|| {
            if input.exists() {
                format!("inspect {}", input.display())
            } else {
                format!("{} does not exist", input.display())
            }
        })?;
        let file_type = metadata.file_type();

        if file_type.is_dir() {
            if !recursive {
                bail!("{} is a directory (use --recursive)", input.display());
            }
            for entry in WalkDir::new(input).follow_links(false).sort_by_file_name() {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        warnings.push(format!("cannot read directory entry: {error}"));
                        continue;
                    }
                };
                let entry_path = entry.path();
                let entry_type = entry.file_type();
                if entry_type.is_dir() {
                    continue;
                }
                if entry_type.is_symlink() {
                    match fs::metadata(entry_path) {
                        Ok(target) if target.is_dir() => {
                            warnings.push(format!(
                                "skipping symlinked directory {} (not followed)",
                                entry_path.display()
                            ));
                            continue;
                        }
                        Ok(target) if target.is_file() => {
                            push(entry_path, symlink_kind(entry_path)?)?;
                        }
                        Ok(_) => {
                            warnings.push(format!(
                                "skipping symlink to non-regular target {}",
                                entry_path.display()
                            ));
                        }
                        Err(error) => {
                            warnings.push(format!(
                                "skipping broken symlink {}: {error}",
                                entry_path.display()
                            ));
                        }
                    }
                } else if entry_type.is_file() {
                    push(entry_path, EntryKind::File)?;
                } else {
                    warnings.push(format!(
                        "skipping non-regular file {}",
                        entry_path.display()
                    ));
                }
            }
        } else if file_type.is_symlink() {
            match fs::metadata(input) {
                Ok(target) if target.is_dir() => {
                    warnings.push(format!(
                        "skipping symlinked directory {} (not followed)",
                        input.display()
                    ));
                }
                Ok(target) if target.is_file() => {
                    push(input, symlink_kind(input)?)?;
                }
                Ok(_) => warnings.push(format!(
                    "skipping symlink to non-regular target {}",
                    input.display()
                )),
                Err(error) => warnings.push(format!(
                    "skipping broken symlink {}: {error}",
                    input.display()
                )),
            }
        } else if file_type.is_file() {
            push(input, EntryKind::File)?;
        } else {
            warnings.push(format!("skipping non-regular file {}", input.display()));
        }
    }

    found.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(found)
}

/// Compute the manifest entry for one scanned file/symlink.
fn digest_scanned(algo: ChecksumAlgo, scanned: &ScannedFile) -> Result<ManifestEntry> {
    match &scanned.kind {
        EntryKind::File => {
            let digest = hash_file(algo, &scanned.absolute)?;
            Ok(ManifestEntry {
                path: scanned.path.clone(),
                size: Some(digest.size),
                hash: digest.hash,
                kind: EntryKind::File,
            })
        }
        EntryKind::Symlink { target } => Ok(ManifestEntry {
            path: scanned.path.clone(),
            size: Some(target.len() as u64),
            hash: hash_bytes(algo, target.as_bytes()),
            kind: EntryKind::Symlink {
                target: target.clone(),
            },
        }),
    }
}

/// Hash all scanned entries in parallel, preserving deterministic order.
pub fn hash_scanned(algo: ChecksumAlgo, scanned: &[ScannedFile]) -> Result<Vec<ManifestEntry>> {
    let mut entries: Vec<ManifestEntry> = scanned
        .par_iter()
        .map(|file| digest_scanned(algo, file))
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

/// Per-file verification result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileStatus {
    Ok,
    Mismatch { reason: String },
    Missing,
    Error { error: String },
}

/// Verification result for one manifest entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVerification {
    pub entry: ManifestEntry,
    pub actual_hash: Option<String>,
    pub actual_size: Option<u64>,
    pub status: FileStatus,
}

fn verification_error(entry: &ManifestEntry, error: String) -> FileVerification {
    FileVerification {
        entry: entry.clone(),
        actual_hash: None,
        actual_size: None,
        status: FileStatus::Error { error },
    }
}

fn verify_entry(algo: ChecksumAlgo, entry: &ManifestEntry, absolute: &Path) -> FileVerification {
    let metadata = match fs::symlink_metadata(absolute) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return FileVerification {
                entry: entry.clone(),
                actual_hash: None,
                actual_size: None,
                status: FileStatus::Missing,
            };
        }
        Err(error) => return verification_error(entry, error.to_string()),
    };

    match &entry.kind {
        EntryKind::File => {
            if !metadata.file_type().is_file() {
                let found = if metadata.file_type().is_symlink() {
                    "symlink"
                } else if metadata.is_dir() {
                    "directory"
                } else {
                    "non-regular file"
                };
                return FileVerification {
                    entry: entry.clone(),
                    actual_hash: None,
                    actual_size: None,
                    status: FileStatus::Mismatch {
                        reason: format!("expected regular file, found {found}"),
                    },
                };
            }
            match hash_file(algo, absolute) {
                Ok(digest) => {
                    let mut reasons: Vec<String> = Vec::new();
                    if !digest.hash.eq_ignore_ascii_case(&entry.hash) {
                        reasons.push("content hash differs".to_string());
                    }
                    if let Some(expected_size) = entry.size {
                        if expected_size != digest.size {
                            reasons.push(format!(
                                "size differs (expected {expected_size}, got {})",
                                digest.size
                            ));
                        }
                    }
                    let status = if reasons.is_empty() {
                        FileStatus::Ok
                    } else {
                        FileStatus::Mismatch {
                            reason: reasons.join("; "),
                        }
                    };
                    FileVerification {
                        entry: entry.clone(),
                        actual_hash: Some(digest.hash),
                        actual_size: Some(digest.size),
                        status,
                    }
                }
                Err(error) => verification_error(entry, format!("{error:#}")),
            }
        }
        EntryKind::Symlink { target } => {
            if !metadata.file_type().is_symlink() {
                let found = if metadata.is_file() {
                    "regular file"
                } else if metadata.is_dir() {
                    "directory"
                } else {
                    "non-symlink"
                };
                return FileVerification {
                    entry: entry.clone(),
                    actual_hash: None,
                    actual_size: None,
                    status: FileStatus::Mismatch {
                        reason: format!("expected symlink, found {found}"),
                    },
                };
            }
            match fs::read_link(absolute) {
                Ok(link) => {
                    let actual_target = link.to_string_lossy().into_owned();
                    let actual_hash = hash_bytes(algo, actual_target.as_bytes());
                    let actual_size = actual_target.len() as u64;
                    let reason = if actual_target != *target {
                        Some(format!(
                            "symlink target changed from '{target}' to '{actual_target}'"
                        ))
                    } else if !actual_hash.eq_ignore_ascii_case(&entry.hash) {
                        Some("symlink target hash differs".to_string())
                    } else if entry.size.is_some_and(|expected| expected != actual_size) {
                        Some(format!(
                            "size differs (expected {}, got {actual_size})",
                            entry.size.unwrap_or(0)
                        ))
                    } else {
                        None
                    };
                    FileVerification {
                        entry: entry.clone(),
                        actual_hash: Some(actual_hash),
                        actual_size: Some(actual_size),
                        status: match reason {
                            None => FileStatus::Ok,
                            Some(reason) => FileStatus::Mismatch { reason },
                        },
                    }
                }
                Err(error) => verification_error(entry, format!("{error:#}")),
            }
        }
    }
}

/// Verify all entries of a manifest, sorted by path. Never stops early.
pub fn verify_manifest_entries(manifest: &ChecksumManifest, base: &Path) -> Vec<FileVerification> {
    let mut entries: Vec<&ManifestEntry> = manifest.entries.iter().collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
        .into_iter()
        .map(|entry| verify_entry(manifest.algo, entry, &base.join(&entry.path)))
        .collect()
}

/// Scope of an `audit --manifest` run, relative to the manifest base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditScope {
    /// Only this exact relative path.
    File(String),
    /// This relative directory and everything below it (empty = the whole base).
    Dir(String),
}

impl AuditScope {
    pub fn includes(&self, path: &str) -> bool {
        match self {
            AuditScope::File(file) => file == path,
            AuditScope::Dir(prefix) => {
                if prefix.is_empty() {
                    return true;
                }
                path.strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            }
        }
    }
}

/// Build audit scopes from the `paths` arguments, relative to `base`.
pub fn audit_scopes(paths: &[PathBuf], base: &Path) -> Result<Vec<AuditScope>> {
    let base = clean_absolute(base);
    let mut scopes = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata =
            fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
        let relative = relative_manifest_path(&base, path)?;
        if metadata.file_type().is_dir() {
            scopes.push(AuditScope::Dir(relative));
        } else {
            scopes.push(AuditScope::File(relative));
        }
    }
    Ok(scopes)
}

/// Comparison status for `audit --manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditStatus {
    Unchanged,
    Modified { reason: String },
    Missing,
    New,
}

/// One entry of an audit comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub path: String,
    pub status: AuditStatus,
    pub expected: Option<ManifestEntry>,
    pub actual: Option<ManifestEntry>,
}

fn entry_difference(expected: &ManifestEntry, actual: &ManifestEntry) -> Option<String> {
    match (&expected.kind, &actual.kind) {
        (EntryKind::File, EntryKind::File) => {
            if !expected.hash.eq_ignore_ascii_case(&actual.hash) {
                Some("content hash differs".to_string())
            } else if expected.size.is_some() && expected.size != actual.size {
                Some(format!(
                    "size differs (expected {}, got {})",
                    expected.size.unwrap_or(0),
                    actual.size.unwrap_or(0)
                ))
            } else {
                None
            }
        }
        (
            EntryKind::Symlink {
                target: expected_target,
            },
            EntryKind::Symlink {
                target: actual_target,
            },
        ) => {
            if expected_target != actual_target {
                Some(format!(
                    "symlink target changed from '{expected_target}' to '{actual_target}'"
                ))
            } else if !expected.hash.eq_ignore_ascii_case(&actual.hash) {
                Some("symlink target hash differs".to_string())
            } else if expected.size.is_some() && expected.size != actual.size {
                Some(format!(
                    "size differs (expected {}, got {})",
                    expected.size.unwrap_or(0),
                    actual.size.unwrap_or(0)
                ))
            } else {
                None
            }
        }
        (EntryKind::File, EntryKind::Symlink { .. }) => {
            Some("expected regular file, found symlink".to_string())
        }
        (EntryKind::Symlink { .. }, EntryKind::File) => {
            Some("expected symlink, found regular file".to_string())
        }
    }
}

/// Compare expected manifest entries with actual entries.
///
/// When `scopes` is `Some`, manifest entries outside every scope are ignored;
/// newly discovered entries are always reported as `New`. Results are sorted by
/// path.
pub fn compare_entries(
    expected: &[ManifestEntry],
    actual: &[ManifestEntry],
    scopes: Option<&[AuditScope]>,
) -> Vec<AuditReport> {
    let expected_map: BTreeMap<&str, &ManifestEntry> = expected
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let actual_map: BTreeMap<&str, &ManifestEntry> = actual
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut reports: Vec<AuditReport> = Vec::new();

    for (path, expected_entry) in &expected_map {
        if let Some(scopes) = scopes {
            if !scopes.iter().any(|scope| scope.includes(path)) {
                continue;
            }
        }
        match actual_map.get(path) {
            Some(actual_entry) => {
                let status = match entry_difference(expected_entry, actual_entry) {
                    None => AuditStatus::Unchanged,
                    Some(reason) => AuditStatus::Modified { reason },
                };
                reports.push(AuditReport {
                    path: (*path).to_string(),
                    status,
                    expected: Some((*expected_entry).clone()),
                    actual: Some((*actual_entry).clone()),
                });
            }
            None => reports.push(AuditReport {
                path: (*path).to_string(),
                status: AuditStatus::Missing,
                expected: Some((*expected_entry).clone()),
                actual: None,
            }),
        }
    }
    for (path, actual_entry) in &actual_map {
        if expected_map.contains_key(path) {
            continue;
        }
        reports.push(AuditReport {
            path: (*path).to_string(),
            status: AuditStatus::New,
            expected: None,
            actual: Some((*actual_entry).clone()),
        });
    }
    reports.sort_by(|left, right| left.path.cmp(&right.path));
    reports
}

fn emit_failure(ctx: &Context, data: Value, error: anyhow::Error) -> Result<()> {
    let message = format!("{error:#}");
    if ctx.json {
        json_error(&data, &message);
    } else {
        eprintln!("error: {message}");
    }
    Err(error)
}

fn print_warnings(ctx: &Context, warnings: &[String]) {
    if !ctx.quiet && !ctx.json {
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
    }
}

fn run_create(args: &ChecksumCreateArgs, ctx: &Context) -> Result<()> {
    let output_display = args.output.to_string_lossy().to_string();
    let output_absolute = clean_absolute(&args.output);
    let base = output_absolute
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| clean_absolute(Path::new(".")));

    let mut warnings: Vec<String> = Vec::new();
    let scanned = match collect_checksum_files(
        &args.paths,
        &base,
        args.recursive,
        Some(&output_absolute),
        &mut warnings,
    ) {
        Ok(scanned) => scanned,
        Err(error) => {
            let message = format!("{error:#}");
            return emit_failure(
                ctx,
                json!({"status": "error", "output": output_display, "error": message}),
                error,
            );
        }
    };

    let mut scanned = scanned;
    if args.algo == ChecksumAlgo::Sha256 {
        let mut files = Vec::new();
        for entry in scanned {
            if matches!(entry.kind, EntryKind::Symlink { .. }) {
                warnings.push(format!(
                    "sha256 manifests cannot record symlink '{}'; skipped",
                    entry.path
                ));
            } else {
                files.push(entry);
            }
        }
        scanned = files;
    }
    print_warnings(ctx, &warnings);

    if scanned.is_empty() {
        let error = anyhow!("no files to checksum");
        let message = format!("{error:#}");
        return emit_failure(
            ctx,
            json!({"status": "error", "output": output_display, "error": message, "warnings": warnings}),
            error,
        );
    }

    let entries = match hash_scanned(args.algo, &scanned) {
        Ok(entries) => entries,
        Err(error) => {
            let message = format!("{error:#}");
            return emit_failure(
                ctx,
                json!({"status": "error", "output": output_display, "error": message, "warnings": warnings}),
                error,
            );
        }
    };
    let manifest = ChecksumManifest {
        algo: args.algo,
        version: 1,
        root: ".".to_string(),
        entries,
    };
    let rendered = match render_manifest(&manifest) {
        Ok(rendered) => rendered,
        Err(error) => {
            let message = format!("{error:#}");
            return emit_failure(
                ctx,
                json!({"status": "error", "output": output_display, "error": message, "warnings": warnings}),
                error,
            );
        }
    };

    let apply = args.apply && !ctx.dry_run;
    if args.apply && ctx.dry_run && !ctx.json && !ctx.quiet {
        ctx.say(
            "Preview only: --apply is ignored because --dry-run is active; no file was written.",
        );
    }
    if apply {
        if let Err(error) = check_output(&args.output, args.overwrite)
            .and_then(|_| write_atomic(&args.output, rendered.as_bytes()))
        {
            let message = format!("{error:#}");
            return emit_failure(
                ctx,
                json!({"status": "error", "output": output_display, "error": message, "warnings": warnings}),
                error,
            );
        }
    }

    let status = if apply { "written" } else { "preview" };
    let data = json!({
        "status": status,
        "output": output_display,
        "algo": args.algo.as_str(),
        "entries": manifest.entries.len(),
        "root": manifest.root,
        "manifest": rendered,
    });
    if ctx.json {
        emit_json(&data, true, &warnings, &[]);
    } else if apply {
        ctx.say(&format!(
            "Wrote {} ({} entries, {})",
            args.output.display(),
            manifest.entries.len(),
            args.algo.as_str()
        ));
    } else {
        ctx.say(&format!(
            "Preview: would write {} ({} entries, {}) (use --apply)",
            args.output.display(),
            manifest.entries.len(),
            args.algo.as_str()
        ));
        if !ctx.quiet {
            print!("{rendered}");
        }
    }
    Ok(())
}

fn verification_json(verification: &FileVerification, algo: ChecksumAlgo) -> Value {
    let entry = &verification.entry;
    match &verification.status {
        FileStatus::Ok => json!({
            "path": entry.path,
            "status": "ok",
            "algo": algo.as_str(),
            "hash": verification.actual_hash,
            "size": verification.actual_size,
        }),
        FileStatus::Mismatch { reason } => json!({
            "path": entry.path,
            "status": "mismatch",
            "algo": algo.as_str(),
            "expected_hash": entry.hash,
            "expected_size": entry.size,
            "actual_hash": verification.actual_hash,
            "actual_size": verification.actual_size,
            "reason": reason,
        }),
        FileStatus::Missing => json!({
            "path": entry.path,
            "status": "missing",
            "algo": algo.as_str(),
            "expected_hash": entry.hash,
            "expected_size": entry.size,
        }),
        FileStatus::Error { error } => json!({
            "path": entry.path,
            "status": "error",
            "algo": algo.as_str(),
            "expected_hash": entry.hash,
            "expected_size": entry.size,
            "error": error,
        }),
    }
}

fn verification_message(verification: &FileVerification) -> Option<String> {
    match &verification.status {
        FileStatus::Ok => None,
        FileStatus::Mismatch { reason } => Some(format!(
            "checksum mismatch: {} ({reason})",
            verification.entry.path
        )),
        FileStatus::Missing => Some(format!("missing file: {}", verification.entry.path)),
        FileStatus::Error { error } => {
            Some(format!("cannot check {}: {error}", verification.entry.path))
        }
    }
}

fn run_verify(args: &ChecksumVerifyArgs, ctx: &Context) -> Result<()> {
    let manifest_display = args.manifest.to_string_lossy().to_string();
    let text = match fs::read_to_string(&args.manifest) {
        Ok(text) => text,
        Err(error) => {
            let error = anyhow::Error::new(error)
                .context(format!("read manifest {}", args.manifest.display()));
            return emit_failure(
                ctx,
                json!({"status": "error", "manifest": manifest_display}),
                error,
            );
        }
    };
    let manifest = match parse_manifest(&text) {
        Ok(manifest) => manifest,
        Err(error) => {
            let error = error.context(format!("parse manifest {}", args.manifest.display()));
            return emit_failure(
                ctx,
                json!({"status": "error", "manifest": manifest_display}),
                error,
            );
        }
    };
    let base = manifest_base(&args.manifest, &manifest.root, args.root.as_deref());
    let verifications = verify_manifest_entries(&manifest, &base);

    let mut ok = 0usize;
    let mut mismatched = 0usize;
    let mut missing = 0usize;
    let mut errors = 0usize;
    for verification in &verifications {
        let message = verification_message(verification);
        match &verification.status {
            FileStatus::Ok => ok += 1,
            FileStatus::Mismatch { .. } => mismatched += 1,
            FileStatus::Missing => missing += 1,
            FileStatus::Error { .. } => errors += 1,
        }
        if ctx.json {
            let failed = message.is_some();
            emit_json(
                &verification_json(verification, manifest.algo),
                !failed,
                &[],
                &message.clone().into_iter().collect::<Vec<_>>(),
            );
        } else {
            match &verification.status {
                FileStatus::Ok => ctx.say(&format!("OK        {}", verification.entry.path)),
                FileStatus::Mismatch { reason } => {
                    ctx.say(&format!("MISMATCH  {} ({reason})", verification.entry.path))
                }
                FileStatus::Missing => ctx.say(&format!("MISSING   {}", verification.entry.path)),
                FileStatus::Error { error } => {
                    ctx.say(&format!("ERROR     {} ({error})", verification.entry.path))
                }
            }
        }
    }

    let failed_count = mismatched + missing + errors;
    let final_message = format!(
        "verification failed: {mismatched} mismatch(es), {missing} missing, {errors} error(s) in {} entry(ies)",
        verifications.len()
    );
    let summary_errors: Vec<String> = if failed_count > 0 {
        vec![final_message.clone()]
    } else {
        Vec::new()
    };
    let summary = json!({
        "status": if failed_count == 0 { "ok" } else { "failed" },
        "manifest": manifest_display,
        "algo": manifest.algo.as_str(),
        "root": base.to_string_lossy(),
        "checked": verifications.len(),
        "ok": ok,
        "mismatch": mismatched,
        "missing": missing,
        "errors": errors,
    });
    if ctx.json {
        emit_json(&summary, failed_count == 0, &[], &summary_errors);
    } else {
        ctx.say(&format!(
            "Verified {} entry(ies): {} ok, {} mismatch, {} missing, {} error(s) [{}]",
            verifications.len(),
            ok,
            mismatched,
            missing,
            errors,
            manifest.algo.as_str()
        ));
    }
    if failed_count > 0 {
        bail!("{final_message}");
    }
    Ok(())
}

fn inventory_line(entry: &ManifestEntry) -> String {
    let base = format!(
        "{}  {:>10}  {}",
        entry.hash,
        entry.size.unwrap_or(0),
        entry.path
    );
    match &entry.kind {
        EntryKind::File => base,
        EntryKind::Symlink { target } => format!("{base} -> {target}"),
    }
}

fn inventory_entry_json(entry: &ManifestEntry) -> Value {
    let mut value = json!({
        "path": entry.path,
        "status": "inventory",
        "hash": entry.hash,
        "size": entry.size,
    });
    match &entry.kind {
        EntryKind::File => {
            value["type"] = json!("file");
        }
        EntryKind::Symlink { target } => {
            value["type"] = json!("symlink");
            value["target"] = json!(target);
        }
    }
    value
}

fn audit_report_json(report: &AuditReport) -> (Value, bool, Option<String>) {
    let data = match &report.status {
        AuditStatus::Unchanged => json!({
            "path": report.path,
            "status": "unchanged",
            "type": report.actual.as_ref().map(|entry| match entry.kind { EntryKind::File => "file", EntryKind::Symlink { .. } => "symlink" }),
            "expected": report.expected.as_ref().map(ManifestEntry::json_value),
            "actual": report.actual.as_ref().map(ManifestEntry::json_value),
        }),
        AuditStatus::Modified { reason } => json!({
            "path": report.path,
            "status": "modified",
            "reason": reason,
            "expected": report.expected.as_ref().map(ManifestEntry::json_value),
            "actual": report.actual.as_ref().map(ManifestEntry::json_value),
        }),
        AuditStatus::Missing => json!({
            "path": report.path,
            "status": "missing",
            "expected": report.expected.as_ref().map(ManifestEntry::json_value),
            "actual": Value::Null,
        }),
        AuditStatus::New => json!({
            "path": report.path,
            "status": "new",
            "expected": Value::Null,
            "actual": report.actual.as_ref().map(ManifestEntry::json_value),
        }),
    };
    match &report.status {
        AuditStatus::Unchanged | AuditStatus::New => (data, true, None),
        AuditStatus::Modified { reason } => (
            data,
            false,
            Some(format!("modified: {} ({reason})", report.path)),
        ),
        AuditStatus::Missing => (data, false, Some(format!("missing: {}", report.path))),
    }
}

fn run_audit(args: &ChecksumAuditArgs, ctx: &Context) -> Result<()> {
    let manifest_display = args
        .manifest
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());

    let (manifest, manifest_path, base, algo, skip) = match &args.manifest {
        Some(path) => {
            let text = match fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    let error = anyhow::Error::new(error)
                        .context(format!("read manifest {}", path.display()));
                    return emit_failure(
                        ctx,
                        json!({"status": "error", "manifest": manifest_display}),
                        error,
                    );
                }
            };
            let manifest = match parse_manifest(&text) {
                Ok(manifest) => manifest,
                Err(error) => {
                    let error = error.context(format!("parse manifest {}", path.display()));
                    return emit_failure(
                        ctx,
                        json!({"status": "error", "manifest": manifest_display}),
                        error,
                    );
                }
            };
            let base = manifest_base(path, &manifest.root, args.root.as_deref());
            let algo = manifest.algo;
            (
                Some(manifest),
                Some(path.clone()),
                base,
                algo,
                Some(clean_absolute(path)),
            )
        }
        None => {
            let base = match &args.root {
                Some(root) => clean_absolute(root),
                None => clean_absolute(Path::new(".")),
            };
            (None, None, base, args.algo, None)
        }
    };

    let mut warnings: Vec<String> = Vec::new();
    let scanned = match collect_checksum_files(
        &args.paths,
        &base,
        true,
        skip.as_deref(),
        &mut warnings,
    ) {
        Ok(scanned) => scanned,
        Err(error) => {
            let message = format!("{error:#}");
            let data = match &manifest_path {
                Some(path) => {
                    json!({"status": "error", "manifest": path.to_string_lossy(), "error": message})
                }
                None => json!({"status": "error", "error": message}),
            };
            return emit_failure(ctx, data, error);
        }
    };
    print_warnings(ctx, &warnings);

    if manifest.is_none() && scanned.is_empty() {
        let error = anyhow!("no files to audit");
        let message = format!("{error:#}");
        return emit_failure(ctx, json!({"status": "error", "error": message}), error);
    }

    let actual = match hash_scanned(algo, &scanned) {
        Ok(actual) => actual,
        Err(error) => {
            let message = format!("{error:#}");
            let data = match &manifest_path {
                Some(path) => {
                    json!({"status": "error", "manifest": path.to_string_lossy(), "error": message})
                }
                None => json!({"status": "error", "error": message}),
            };
            return emit_failure(ctx, data, error);
        }
    };

    let Some(manifest) = manifest else {
        let files = actual
            .iter()
            .filter(|entry| matches!(entry.kind, EntryKind::File))
            .count();
        let symlinks = actual.len() - files;
        let bytes: u64 = actual.iter().filter_map(|entry| entry.size).sum();
        for entry in &actual {
            if ctx.json {
                emit_json(&inventory_entry_json(entry), true, &[], &[]);
            } else {
                ctx.say(&inventory_line(entry));
            }
        }
        let summary = json!({
            "status": "inventory",
            "algo": algo.as_str(),
            "root": base.to_string_lossy(),
            "entries": actual.len(),
            "files": files,
            "symlinks": symlinks,
            "bytes": bytes,
        });
        if ctx.json {
            emit_json(&summary, true, &warnings, &[]);
        } else {
            ctx.say(&format!(
                "Hashed {} entries ({} files, {} symlinks, {} [{}])",
                actual.len(),
                files,
                symlinks,
                human_bytes(bytes),
                algo.as_str()
            ));
        }
        return Ok(());
    };

    let scopes = match audit_scopes(&args.paths, &base) {
        Ok(scopes) => scopes,
        Err(error) => {
            let message = format!("{error:#}");
            let data = match &manifest_path {
                Some(path) => {
                    json!({"status": "error", "manifest": path.to_string_lossy(), "error": message})
                }
                None => json!({"status": "error", "error": message}),
            };
            return emit_failure(ctx, data, error);
        }
    };
    let reports = compare_entries(&manifest.entries, &actual, Some(&scopes));

    let mut unchanged = 0usize;
    let mut modified = 0usize;
    let mut missing = 0usize;
    let mut new = 0usize;
    for report in &reports {
        match &report.status {
            AuditStatus::Unchanged => unchanged += 1,
            AuditStatus::Modified { .. } => modified += 1,
            AuditStatus::Missing => missing += 1,
            AuditStatus::New => new += 1,
        }
        if ctx.json {
            let (data, ok, error) = audit_report_json(report);
            emit_json(&data, ok, &[], &error.into_iter().collect::<Vec<_>>());
        } else {
            match &report.status {
                AuditStatus::Unchanged => ctx.say(&format!("UNCHANGED {}", report.path)),
                AuditStatus::Modified { reason } => {
                    ctx.say(&format!("MODIFIED  {} ({reason})", report.path))
                }
                AuditStatus::Missing => ctx.say(&format!("MISSING   {}", report.path)),
                AuditStatus::New => ctx.say(&format!("NEW       {}", report.path)),
            }
        }
    }

    let checked = unchanged + modified + missing;
    let ignored = manifest.entries.len().saturating_sub(checked);
    let failed = modified > 0 || missing > 0;
    let final_message = format!("audit found {modified} modified and {missing} missing file(s)");
    let summary_errors: Vec<String> = if failed {
        vec![final_message.clone()]
    } else {
        Vec::new()
    };
    let summary = json!({
        "status": if failed { "drift" } else { "ok" },
        "manifest": manifest_path.as_ref().map(|path| path.to_string_lossy().to_string()),
        "algo": manifest.algo.as_str(),
        "root": base.to_string_lossy(),
        "checked": checked,
        "unchanged": unchanged,
        "modified": modified,
        "missing": missing,
        "new": new,
        "ignored": ignored,
    });
    if ctx.json {
        emit_json(&summary, !failed, &warnings, &summary_errors);
    } else {
        ctx.say(&format!(
            "Audit: {unchanged} unchanged, {modified} modified, {missing} missing, {new} new ({checked} checked, {ignored} out of scope)"
        ));
    }
    if failed {
        bail!("{final_message}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use clap::CommandFactory;
    use std::sync::Mutex;

    static STDOUT_LOCK: Mutex<()> = Mutex::new(());

    fn json_ctx() -> Context {
        let mut ctx = test_ctx();
        ctx.json = true;
        ctx
    }

    fn create_args(paths: Vec<PathBuf>, algo: ChecksumAlgo, output: PathBuf) -> ChecksumCreateArgs {
        ChecksumCreateArgs {
            paths,
            algo,
            output,
            recursive: false,
            apply: true,
            overwrite: false,
        }
    }

    fn run(cmd: ChecksumCmd) -> Result<()> {
        let _guard = STDOUT_LOCK.lock().unwrap();
        ChecksumTool { cmd }.run(&json_ctx())
    }

    fn run_with(cmd: ChecksumCmd, ctx: &Context) -> Result<()> {
        let _guard = STDOUT_LOCK.lock().unwrap();
        ChecksumTool { cmd }.run(ctx)
    }

    #[test]
    fn known_vectors() {
        assert_eq!(
            hash_bytes(ChecksumAlgo::Sha256, b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash_bytes(ChecksumAlgo::Blake3, b"abc"),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        // Empty slices also work.
        assert_eq!(
            hash_bytes(ChecksumAlgo::Sha256, b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn streaming_file_hash_matches_byte_hash_across_chunks() {
        let dir = tmpdir("checksum-stream");
        let path = dir.join("large.bin");
        let data: Vec<u8> = (0..(300 * 1024 + 7))
            .map(|index| (index % 251) as u8)
            .collect();
        fs::write(&path, &data).unwrap();
        for algo in [ChecksumAlgo::Blake3, ChecksumAlgo::Sha256] {
            let digest = hash_file(algo, &path).unwrap();
            assert_eq!(digest.size, data.len() as u64);
            assert_eq!(digest.hash, hash_bytes(algo, &data));
        }
    }

    #[test]
    fn create_verify_roundtrip_sha256_and_blake3() {
        for (algo, label) in [
            (ChecksumAlgo::Sha256, "sha256"),
            (ChecksumAlgo::Blake3, "blake3"),
        ] {
            let dir = tmpdir(&format!("checksum-roundtrip-{label}"));
            fs::write(dir.join("a.txt"), "alpha").unwrap();
            fs::write(dir.join("b.txt"), "beta!").unwrap();
            let manifest_path = dir.join("CHECKSUMS");

            run(ChecksumCmd::Create(create_args(
                vec![dir.join("b.txt"), dir.join("a.txt")],
                algo,
                manifest_path.clone(),
            )))
            .unwrap();

            let text = fs::read_to_string(&manifest_path).unwrap();
            let parsed = parse_manifest(&text).unwrap();
            assert_eq!(parsed.algo, algo);
            assert_eq!(parsed.version, 1);
            assert_eq!(parsed.root, ".");
            assert_eq!(parsed.entries.len(), 2);
            assert_eq!(parsed.entries[0].path, "a.txt");
            assert_eq!(parsed.entries[1].path, "b.txt");
            if algo == ChecksumAlgo::Blake3 {
                assert_eq!(parsed.entries[0].size, Some(5));
            } else {
                // The GNU text format has no size field.
                assert_eq!(parsed.entries[0].size, None);
            }
            assert_eq!(parsed.entries[0].hash, hash_bytes(algo, b"alpha"));

            if algo == ChecksumAlgo::Sha256 {
                let expected = format!(
                    "{}  a.txt\n{}  b.txt\n",
                    hash_bytes(algo, b"alpha"),
                    hash_bytes(algo, b"beta!")
                );
                assert_eq!(text, expected, "GNU sha256sum-compatible format");
            } else {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["version"], 1);
                assert_eq!(value["algo"], "blake3");
                assert_eq!(value["root"], ".");
                assert_eq!(value["entries"][0]["path"], "a.txt");
                assert_eq!(value["entries"][0]["size"], 5);
                assert_eq!(
                    value["entries"][0]["hash"],
                    hash_bytes(algo, b"alpha").as_str()
                );
            }

            // Happy-path verify.
            run(ChecksumCmd::Verify(ChecksumVerifyArgs {
                manifest: manifest_path.clone(),
                root: None,
            }))
            .unwrap();

            // Tamper detection: verification reports every entry and fails.
            fs::write(dir.join("b.txt"), "tampered").unwrap();
            let verifications = verify_manifest_entries(&parsed, &dir);
            assert_eq!(verifications.len(), 2);
            assert_eq!(verifications[0].status, FileStatus::Ok);
            assert!(matches!(
                verifications[1].status,
                FileStatus::Mismatch { .. }
            ));
            let error = run(ChecksumCmd::Verify(ChecksumVerifyArgs {
                manifest: manifest_path.clone(),
                root: None,
            }))
            .unwrap_err()
            .to_string();
            assert!(error.contains("verification failed"), "{error}");

            // Missing file detection for a single entry.
            fs::remove_file(dir.join("a.txt")).unwrap();
            let verifications = verify_manifest_entries(&parsed, &dir);
            assert_eq!(verifications[0].status, FileStatus::Missing);
            assert!(matches!(
                verifications[1].status,
                FileStatus::Mismatch { .. }
            ));
            let error = run(ChecksumCmd::Verify(ChecksumVerifyArgs {
                manifest: manifest_path,
                root: None,
            }))
            .unwrap_err()
            .to_string();
            assert!(error.contains("missing"), "{error}");
        }
    }

    #[test]
    fn create_preview_is_safe_and_dry_run_wins() {
        let dir = tmpdir("checksum-preview");
        fs::write(dir.join("a.txt"), "alpha").unwrap();
        let manifest = dir.join("CHECKSUMS");

        let mut args = create_args(
            vec![dir.join("a.txt")],
            ChecksumAlgo::Blake3,
            manifest.clone(),
        );
        args.apply = false;
        run(ChecksumCmd::Create(args.clone())).unwrap();
        assert!(!manifest.exists(), "preview must not write the manifest");

        args.apply = true;
        let mut ctx = json_ctx();
        ctx.dry_run = true;
        run_with(ChecksumCmd::Create(args), &ctx).unwrap();
        assert!(!manifest.exists(), "--dry-run must win over --apply");
    }

    #[test]
    fn existing_manifest_requires_overwrite() {
        let dir = tmpdir("checksum-overwrite");
        fs::write(dir.join("a.txt"), "alpha").unwrap();
        let manifest = dir.join("CHECKSUMS");
        fs::write(&manifest, "old manifest\n").unwrap();

        let error = run(ChecksumCmd::Create(create_args(
            vec![dir.join("a.txt")],
            ChecksumAlgo::Blake3,
            manifest.clone(),
        )))
        .unwrap_err()
        .to_string();
        assert!(error.contains("--overwrite"), "{error}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "old manifest\n");

        let mut args = create_args(
            vec![dir.join("a.txt")],
            ChecksumAlgo::Blake3,
            manifest.clone(),
        );
        args.overwrite = true;
        run(ChecksumCmd::Create(args)).unwrap();
        assert_ne!(fs::read_to_string(&manifest).unwrap(), "old manifest\n");
        parse_manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
    }

    #[test]
    fn create_requires_recursive_for_directories_and_skips_its_manifest() {
        let dir = tmpdir("checksum-recursive");
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.join("a.txt"), "alpha").unwrap();
        fs::write(nested.join("b.txt"), "beta").unwrap();
        let manifest = dir.join("CHECKSUMS");

        let mut args = create_args(vec![dir.clone()], ChecksumAlgo::Blake3, manifest.clone());
        let error = run(ChecksumCmd::Create(args.clone()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("--recursive"), "{error}");

        args.recursive = true;
        run(ChecksumCmd::Create(args.clone())).unwrap();
        let parsed = parse_manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
        let paths: Vec<&str> = parsed
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(paths, vec!["a.txt", "nested/b.txt"]);

        // Re-creating with the manifest already present must not hash the manifest.
        args.overwrite = true;
        run(ChecksumCmd::Create(args)).unwrap();
        let parsed = parse_manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
        let paths: Vec<&str> = parsed
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(paths, vec!["a.txt", "nested/b.txt"]);
    }

    #[test]
    fn verify_with_root_override() {
        let dir = tmpdir("checksum-root");
        let tree = dir.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("a.txt"), "alpha").unwrap();
        let manifest_dir = dir.join("meta");
        fs::create_dir_all(&manifest_dir).unwrap();
        let manifest = manifest_dir.join("CHECKSUMS");

        // Manifest in meta/ with entries relative to meta/: use common ancestor by
        // putting the input and manifest in the same directory instead.
        let shared = dir.join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("a.txt"), "alpha").unwrap();
        let shared_manifest = shared.join("CHECKSUMS");
        run(ChecksumCmd::Create(create_args(
            vec![shared.join("a.txt")],
            ChecksumAlgo::Blake3,
            shared_manifest.clone(),
        )))
        .unwrap();
        // Copy the manifest into meta/ and verify against an explicit root.
        let copied = manifest_dir.join("COPY");
        fs::copy(&shared_manifest, &copied).unwrap();
        run(ChecksumCmd::Verify(ChecksumVerifyArgs {
            manifest: copied.clone(),
            root: Some(shared.clone()),
        }))
        .unwrap();
        assert!(!manifest.exists());
    }

    #[test]
    fn audit_reports_new_modified_missing_and_unchanged() {
        let dir = tmpdir("checksum-audit");
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.join("a.txt"), "alpha").unwrap();
        fs::write(dir.join("b.txt"), "beta").unwrap();
        fs::write(nested.join("c.txt"), "gamma").unwrap();
        let manifest = dir.join("CHECKSUMS");

        let mut args = create_args(vec![dir.clone()], ChecksumAlgo::Blake3, manifest.clone());
        args.recursive = true;
        run(ChecksumCmd::Create(args)).unwrap();
        let parsed = parse_manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();

        // Modify a, remove b, add d, leave nested/c unchanged.
        fs::write(dir.join("a.txt"), "ALPHA").unwrap();
        fs::remove_file(dir.join("b.txt")).unwrap();
        fs::write(dir.join("d.txt"), "delta").unwrap();

        let reports = compare_entries(
            &parsed.entries,
            &{
                let mut scanned = Vec::new();
                let mut warnings = Vec::new();
                let files = collect_checksum_files(
                    std::slice::from_ref(&dir),
                    &dir,
                    true,
                    Some(&manifest),
                    &mut warnings,
                )
                .unwrap();
                for file in files {
                    scanned.push(digest_scanned(ChecksumAlgo::Blake3, &file).unwrap());
                }
                scanned
            },
            None,
        );
        let by_path: BTreeMap<&str, &AuditStatus> = reports
            .iter()
            .map(|report| (report.path.as_str(), &report.status))
            .collect();
        assert_eq!(
            by_path["a.txt"],
            &AuditStatus::Modified {
                reason: "content hash differs".to_string()
            }
        );
        assert_eq!(by_path["b.txt"], &AuditStatus::Missing);
        assert_eq!(by_path["d.txt"], &AuditStatus::New);
        assert_eq!(by_path["nested/c.txt"], &AuditStatus::Unchanged);

        let error = run(ChecksumCmd::Audit(ChecksumAuditArgs {
            paths: vec![dir.clone()],
            manifest: Some(manifest.clone()),
            root: None,
            algo: ChecksumAlgo::Blake3,
        }))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("modified") && error.contains("missing"),
            "{error}"
        );
    }

    #[test]
    fn audit_scopes_only_report_in_scope_entries() {
        let entry = |path: &str, hash: &str| ManifestEntry {
            path: path.to_string(),
            size: Some(4),
            hash: hash.to_string(),
            kind: EntryKind::File,
        };
        let expected = vec![
            entry("a.txt", &hash_bytes(ChecksumAlgo::Blake3, b"aaaa")),
            entry("b.txt", &hash_bytes(ChecksumAlgo::Blake3, b"bbbb")),
        ];
        let actual = vec![entry("a.txt", &hash_bytes(ChecksumAlgo::Blake3, b"aaaa"))];
        let all = compare_entries(&expected, &actual, None);
        assert_eq!(all.len(), 2);
        let scoped = compare_entries(
            &expected,
            &actual,
            Some(&[AuditScope::File("a.txt".to_string())]),
        );
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].status, AuditStatus::Unchanged);

        let dir = AuditScope::Dir("nested".to_string());
        assert!(dir.includes("nested/a.txt"));
        assert!(!dir.includes("nestedx/a.txt"));
        assert!(AuditScope::Dir(String::new()).includes("anything"));
    }

    #[test]
    fn audit_inventory_without_manifest() {
        let dir = tmpdir("checksum-inventory");
        fs::write(dir.join("a.txt"), "alpha").unwrap();
        fs::write(dir.join("b.txt"), "beta").unwrap();
        run(ChecksumCmd::Audit(ChecksumAuditArgs {
            paths: vec![dir.clone()],
            manifest: None,
            root: Some(dir),
            algo: ChecksumAlgo::Sha256,
        }))
        .unwrap();
    }

    #[test]
    fn parse_handles_crlf_binary_marker_and_gnu_escaping() {
        let hash = hash_bytes(ChecksumAlgo::Sha256, b"x");
        let text = format!(
            "\u{feff}{hash}  a.txt\r\n{hash} *b c.txt\r\n\r\n# comment\r\n\\{hash}  dir/back\\\\slash\\nfile.txt\r\n"
        );
        let parsed = parse_manifest(&text).unwrap();
        assert_eq!(parsed.algo, ChecksumAlgo::Sha256);
        let paths: Vec<&str> = parsed
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(paths, vec!["a.txt", "b c.txt", "dir/back\\slash\nfile.txt"]);
        assert!(parsed.entries.iter().all(|entry| entry.hash == hash));

        // Rendering escapes the special path and round-trips.
        let manifest = ChecksumManifest {
            algo: ChecksumAlgo::Sha256,
            version: 1,
            root: ".".to_string(),
            entries: parsed.entries.clone(),
        };
        let rendered = render_manifest(&manifest).unwrap();
        assert!(rendered.contains("\\") && rendered.contains("\\\\"));
        let reparsed = parse_manifest(&rendered).unwrap();
        assert_eq!(reparsed.entries, parsed.entries);
    }

    #[test]
    fn parse_rejects_malformed_and_absolute_paths() {
        let hash = "a".repeat(64);
        assert!(parse_manifest(&format!("{hash}  /etc/passwd\n")).is_err());
        assert!(parse_manifest(&format!("{hash}  ../ok.txt\n")).is_ok());
        assert!(parse_manifest("not a manifest\n").is_err());
        assert!(parse_manifest(&format!("{}  a.txt\n", "z".repeat(64))).is_err());
        assert!(parse_manifest("").is_err());
        let json = json!({
            "version": 1,
            "algo": "sha256",
            "root": ".",
            "entries": [],
        });
        assert!(parse_manifest(&json.to_string()).is_err());
        let absolute = json!({
            "version": 1,
            "algo": "blake3",
            "root": ".",
            "entries": [{"path": "/abs", "size": 1, "hash": hash}],
        });
        assert!(parse_manifest(&absolute.to_string()).is_err());
    }

    #[test]
    fn clean_and_relative_paths() {
        let base = tmpdir("checksum-paths");
        let nested = base.join("out");
        fs::create_dir_all(&nested).unwrap();
        let file = base.join("a").join("b.txt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "x").unwrap();
        assert_eq!(
            relative_manifest_path(&nested, &file).unwrap(),
            "../a/b.txt"
        );
        assert_eq!(relative_manifest_path(&base, &base).unwrap(), "");
        assert_eq!(
            clean_absolute(&nested.join("..").join("a").join("b.txt")),
            clean_absolute(&file)
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_recorded_for_blake3_and_skipped_for_sha256() {
        use std::os::unix::fs::symlink;

        // BLAKE3: file symlink recorded, directory symlink not followed.
        let dir = tmpdir("checksum-symlink-blake3");
        fs::write(dir.join("target.txt"), "data").unwrap();
        fs::create_dir_all(dir.join("realdir")).unwrap();
        fs::write(dir.join("realdir/inner.txt"), "inner").unwrap();
        symlink("target.txt", dir.join("link.txt")).unwrap();
        symlink("realdir", dir.join("dirlink")).unwrap();
        let manifest = dir.join("CHECKSUMS");
        let mut args = create_args(vec![dir.clone()], ChecksumAlgo::Blake3, manifest.clone());
        args.recursive = true;
        run(ChecksumCmd::Create(args)).unwrap();
        let parsed = parse_manifest(&fs::read_to_string(&manifest).unwrap()).unwrap();
        let paths: Vec<&str> = parsed
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert!(paths.contains(&"realdir/inner.txt"));
        assert!(paths.contains(&"link.txt"));
        assert!(paths.contains(&"target.txt"));
        assert!(!paths.iter().any(|path| path.starts_with("dirlink")));
        let link = parsed
            .entries
            .iter()
            .find(|entry| entry.path == "link.txt")
            .unwrap();
        assert_eq!(
            link.kind,
            EntryKind::Symlink {
                target: "target.txt".to_string()
            }
        );
        assert_eq!(link.size, Some("target.txt".len() as u64));
        assert_eq!(link.hash, hash_bytes(ChecksumAlgo::Blake3, b"target.txt"));
        // Verification works for the recorded symlink and ignores the dir symlink.
        run(ChecksumCmd::Verify(ChecksumVerifyArgs {
            manifest: manifest.clone(),
            root: None,
        }))
        .unwrap();
        // A file symlink whose target changed is detected.
        let target = fs::read_link(dir.join("link.txt")).unwrap();
        assert_eq!(target, PathBuf::from("target.txt"));

        // SHA256: symlinks cannot be represented and are skipped with a warning.
        let dir2 = tmpdir("checksum-symlink-sha256");
        fs::write(dir2.join("target.txt"), "data").unwrap();
        symlink("target.txt", dir2.join("link.txt")).unwrap();
        let manifest2 = dir2.join("SHA256SUMS");
        let mut args2 = create_args(vec![dir2.clone()], ChecksumAlgo::Sha256, manifest2.clone());
        args2.recursive = true;
        run(ChecksumCmd::Create(args2)).unwrap();
        let parsed2 = parse_manifest(&fs::read_to_string(&manifest2).unwrap()).unwrap();
        assert_eq!(parsed2.entries.len(), 1);
        assert_eq!(parsed2.entries[0].path, "target.txt");
    }

    #[test]
    #[cfg(unix)]
    fn verify_detects_symlink_target_change() {
        use std::os::unix::fs::symlink;
        let dir = tmpdir("checksum-symlink-verify");
        fs::write(dir.join("one.txt"), "1").unwrap();
        fs::write(dir.join("two.txt"), "2").unwrap();
        symlink("one.txt", dir.join("link.txt")).unwrap();
        let manifest = ChecksumManifest {
            algo: ChecksumAlgo::Blake3,
            version: 1,
            root: ".".to_string(),
            entries: vec![ManifestEntry {
                path: "link.txt".to_string(),
                size: Some("one.txt".len() as u64),
                hash: hash_bytes(ChecksumAlgo::Blake3, b"one.txt"),
                kind: EntryKind::Symlink {
                    target: "one.txt".to_string(),
                },
            }],
        };
        let verifications = verify_manifest_entries(&manifest, &dir);
        assert_eq!(verifications[0].status, FileStatus::Ok);
        fs::remove_file(dir.join("link.txt")).unwrap();
        symlink("two.txt", dir.join("link.txt")).unwrap();
        let verifications = verify_manifest_entries(&manifest, &dir);
        assert!(matches!(
            verifications[0].status,
            FileStatus::Mismatch { .. }
        ));
    }

    #[test]
    fn clap_definitions_are_valid() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: ChecksumCmd,
        }
        Cli::command().debug_assert();
    }
}
