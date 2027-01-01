//! Content adapters for `tbx search`: plain text chunking, rich document
//! extraction, archive traversal, SQLite column extraction and Git blobs.
//!
//! Everything in this module works on bytes (or a file path where the source
//! format requires one) and returns location-aware [`ChunkSeed`]s. Persisting
//! them, hashing inputs and deciding whether a document changed belongs to the
//! orchestrator in `search.rs`.

use crate::extract::{extract_document, ExtractEngine, ExtractOptions};
use crate::util::{extension_of, temp_dir, which};
use anyhow::{anyhow, bail, Context as _, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use zip::ZipArchive;

/// Incremented whenever extraction/chunk-location behavior changes so an old
/// index is refreshed lazily (documents whose adapter version differs are
/// re-indexed even when their hash is unchanged).
pub(crate) const ADAPTER_VERSION: &str = "2";

/// Upper bound for one Git blob read into memory.
pub(crate) const MAX_GIT_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Plain text/config/code extensions (indexed as overlapping character
/// chunks). Rich document formats are listed separately below.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "text", "md", "markdown", "rst", "adoc", "org", "tex", "log", "csv", "tsv", "json",
    "yaml", "yml", "toml", "ini", "cfg", "conf", "xml", "css", "scss", "sql", "sh", "bash", "zsh",
    "fish", "rs", "py", "js", "ts", "tsx", "jsx", "c", "h", "cpp", "hpp", "java", "go", "rb",
    "php", "lua",
];

const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "ts", "tsx", "jsx", "c", "h", "cpp", "hpp", "java", "go", "rb", "php", "lua",
    "sh", "bash", "zsh", "fish", "sql", "css", "scss", "json", "yaml", "yml", "toml", "ini", "cfg",
    "conf", "xml",
];

const RICH_EXTENSIONS: &[&str] = &[
    "pdf", "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "html", "htm", "xhtml", "epub", "eml",
    "ipynb",
];

const EXTERNAL_DOCUMENT_EXTENSIONS: &[&str] = &["doc", "odt", "rtf", "ods", "odp", "ppsx", "msg"];

const SQLITE_EXTENSIONS: &[&str] = &["sqlite", "sqlite3", "db"];

pub(crate) fn is_plain_text_extension(ext: &str) -> bool {
    TEXT_EXTENSIONS.contains(&ext)
}

pub(crate) fn is_rich_document_extension(ext: &str) -> bool {
    RICH_EXTENSIONS.contains(&ext) || EXTERNAL_DOCUMENT_EXTENSIONS.contains(&ext)
}

pub(crate) fn is_sqlite_extension(ext: &str) -> bool {
    SQLITE_EXTENSIONS.contains(&ext)
}

/// Extensions that can be indexed as content (text, code or document).
/// Archive and SQLite containers are handled by their own adapters.
pub(crate) fn is_indexable_extension(ext: &str) -> bool {
    is_plain_text_extension(ext) || is_rich_document_extension(ext)
}

/// Content kind stored on documents/chunks, used by `--type` filters.
pub(crate) fn content_kind_for_extension(ext: &str) -> &'static str {
    match ext {
        "pdf" => "pdf",
        "docx" | "docm" => "docx",
        "xlsx" | "xlsm" => "xlsx",
        "pptx" | "pptm" => "pptx",
        "html" | "htm" | "xhtml" => "html",
        "epub" => "epub",
        "eml" => "eml",
        "ipynb" => "ipynb",
        "doc" | "odt" | "rtf" | "ods" | "odp" | "ppsx" | "msg" => "document",
        ext if is_sqlite_extension(ext) => "sqlite",
        ext if CODE_EXTENSIONS.contains(&ext) => "code",
        _ => "text",
    }
}

/// Extension of a path/label string, lowercased (no leading dot).
pub(crate) fn extension_of_label(label: &str) -> String {
    extension_of(Path::new(label)).unwrap_or_default()
}

/// Legacy documents (schema v1) only held plain text; classify their paths so
/// `--type`/`--ext` filters behave sensibly before they are re-indexed.
pub(crate) fn classify_legacy_path(path: &str) -> (String, String) {
    let ext = extension_of_label(path);
    (content_kind_for_extension(&ext).to_string(), ext)
}

// ---------------------------------------------------------------------------
// Chunk seeds and locations
// ---------------------------------------------------------------------------

/// One chunk before the document path/commit/archive context is attached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChunkSeed {
    pub text: String,
    pub page: Option<i64>,
    pub line_start: Option<i64>,
    pub line_end: Option<i64>,
    /// Character offset (not bytes), matching the chunking unit.
    pub offset: Option<i64>,
    pub table: Option<String>,
    pub column: Option<String>,
    pub row_id: Option<i64>,
}

/// Result of extracting content from one document/entry/blob.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedContent {
    pub chunks: Vec<ChunkSeed>,
    pub title: Option<String>,
    /// Timestamp (UTC seconds) from document metadata, if any.
    pub doc_date: Option<i64>,
    pub warnings: Vec<String>,
}

/// Human-readable location label used in prompts and `--path` matching.
///
/// SQLite columns use `path#table/column`; PDFs use `path#page/N`; text and
/// extracted documents use line ranges (`path#L12` / `path#L12-20`); chunks
/// without line information fall back to a character offset.
pub(crate) fn format_location(
    path: &str,
    page: Option<i64>,
    line_start: Option<i64>,
    line_end: Option<i64>,
    offset: Option<i64>,
    table: Option<&str>,
    column: Option<&str>,
) -> String {
    if let (Some(table), Some(column)) = (table, column) {
        return format!("{path}#{table}/{column}");
    }
    if let Some(table) = table {
        return format!("{path}#{table}");
    }
    if let Some(page) = page {
        return format!("{path}#page/{page}");
    }
    if let Some(start) = line_start {
        if let Some(end) = line_end {
            if end > start {
                return format!("{path}#L{start}-{end}");
            }
        }
        return format!("{path}#L{start}");
    }
    if let Some(offset) = offset {
        return format!("{path}#char/{offset}");
    }
    path.to_string()
}

struct ChunkSpan {
    text: String,
    /// Character indices relative to the chunked text.
    start: usize,
    end: usize,
}

struct LineIndex {
    /// Character index at which each line starts.
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = vec![0usize];
        for (index, ch) in text.chars().enumerate() {
            if ch == '\n' {
                starts.push(index + 1);
            }
        }
        Self { starts }
    }

    /// 1-based line number containing `char_index`.
    fn line_of(&self, char_index: usize) -> i64 {
        let position = self.starts.partition_point(|start| *start <= char_index);
        position.max(1) as i64
    }
}

fn chunk_text_spans(text: &str, chunk_size: usize, overlap: usize) -> Vec<ChunkSpan> {
    if chunk_size == 0 {
        return Vec::new();
    }
    let step = chunk_size.saturating_sub(overlap).max(1);
    let chars: Vec<char> = text.chars().collect();
    let mut spans = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + chunk_size).min(chars.len());
        spans.push(ChunkSpan {
            text: chars[start..end].iter().collect(),
            start,
            end,
        });
        if end == chars.len() {
            break;
        }
        start += step;
    }
    spans
}

/// Compatibility wrapper returning chunk texts with the original algorithm
/// (`step = chunk_size - overlap`).
#[cfg(test)]
pub(crate) fn chunk_text(text: &str, chunk_size: usize, overlap: usize) -> Vec<String> {
    chunk_text_spans(text, chunk_size, overlap)
        .into_iter()
        .map(|span| span.text)
        .collect()
}

fn line_chunks(text: &str, chunk_size: usize, overlap: usize) -> Vec<ChunkSeed> {
    let index = LineIndex::new(text);
    chunk_text_spans(text, chunk_size, overlap)
        .into_iter()
        .map(|span| {
            let end_index = span.end.saturating_sub(1);
            ChunkSeed {
                text: span.text,
                page: None,
                line_start: Some(index.line_of(span.start)),
                line_end: Some(index.line_of(end_index)),
                offset: Some(span.start as i64),
                table: None,
                column: None,
                row_id: None,
            }
        })
        .collect()
}

fn pdf_page_marker() -> &'static regex::Regex {
    static PAGE_MARKER: OnceLock<regex::Regex> = OnceLock::new();
    PAGE_MARKER.get_or_init(|| {
        regex::Regex::new(r"(?m)^<!-- page ([0-9]+) -->[ \t]*\r?$")
            .expect("valid page marker regex")
    })
}

/// Chunk extracted PDF markdown using its `<!-- page N -->` markers so each
/// chunk carries its page number. Falls back to line chunks when markers are
/// absent (for example an HTML page that happens to use the pdf extension).
fn pdf_chunks(markdown: &str, chunk_size: usize, overlap: usize) -> Vec<ChunkSeed> {
    let markers: Vec<(usize, usize, i64)> = pdf_page_marker()
        .captures_iter(markdown)
        .filter_map(|captures| {
            let full = captures.get(0)?;
            let page = captures.get(1)?.as_str().parse::<i64>().ok()?;
            Some((full.start(), full.end(), page))
        })
        .collect();
    if markers.is_empty() {
        return line_chunks(markdown, chunk_size, overlap);
    }

    let line_index = LineIndex::new(markdown);
    let char_boundaries: Vec<usize> = markdown
        .char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(markdown.len()))
        .collect();
    let char_index = |byte_index: usize| -> usize {
        char_boundaries.partition_point(|boundary| *boundary < byte_index)
    };

    let mut seeds = Vec::new();
    for (marker_position, (_, marker_end, page)) in markers.iter().enumerate() {
        let segment_end = markers
            .get(marker_position + 1)
            .map(|(start, _, _)| *start)
            .unwrap_or(markdown.len());
        if *marker_end >= segment_end {
            continue;
        }
        let raw = &markdown[*marker_end..segment_end];
        let leading = raw.len() - raw.trim_start().len();
        let trimmed_start = raw.trim_start();
        let trimmed = trimmed_start.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        let global_byte_start = *marker_end + leading;
        let base_char = char_index(global_byte_start);

        for span in chunk_text_spans(trimmed, chunk_size, overlap) {
            let global_start = base_char + span.start;
            let global_end = base_char + span.end;
            seeds.push(ChunkSeed {
                text: span.text,
                page: Some(*page),
                line_start: Some(line_index.line_of(global_start)),
                line_end: Some(line_index.line_of(global_end.saturating_sub(1))),
                offset: Some(global_start as i64),
                table: None,
                column: None,
                row_id: None,
            });
        }
    }
    seeds
}

/// Chunk extracted markdown. PDFs use page markers, everything else uses
/// global line numbers and character offsets.
pub(crate) fn chunks_from_markdown(
    markdown: &str,
    extension: &str,
    chunk_size: usize,
    overlap: usize,
) -> Vec<ChunkSeed> {
    if extension.eq_ignore_ascii_case("pdf") {
        pdf_chunks(markdown, chunk_size, overlap)
    } else {
        line_chunks(markdown, chunk_size, overlap)
    }
}

/// True when the content looks binary (NUL byte in the first 8 KiB).
pub(crate) fn is_binary_content(bytes: &[u8]) -> bool {
    bytes.iter().take(8 * 1024).any(|byte| *byte == 0)
}

pub(crate) fn is_sqlite_header(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SQLite format 3\0")
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// Parse a date/time from user input or document metadata into UTC seconds.
/// Accepts RFC 3339, RFC 2822, several naive ISO forms and PDF `D:...` dates.
pub(crate) fn parse_date_utc(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(datetime) = DateTime::parse_from_rfc3339(value) {
        return Some(datetime.timestamp());
    }
    if let Ok(datetime) = DateTime::parse_from_rfc2822(value) {
        return Some(datetime.timestamp());
    }
    for format in [
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(datetime) = NaiveDateTime::parse_from_str(value, format) {
            return Some(datetime.and_utc().timestamp());
        }
    }
    for format in ["%Y-%m-%d", "%Y/%m/%d", "%d/%m/%Y"] {
        if let Ok(date) = NaiveDate::parse_from_str(value, format) {
            return Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp());
        }
    }
    if let Some(rest) = value.strip_prefix("D:") {
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.len() >= 8 {
            if let Ok(date) = NaiveDate::parse_from_str(&digits[..8], "%Y%m%d") {
                let (hour, minute, second) = if digits.len() >= 14 {
                    (
                        digits[8..10].parse().unwrap_or(0),
                        digits[10..12].parse().unwrap_or(0),
                        digits[12..14].parse().unwrap_or(0),
                    )
                } else {
                    (0, 0, 0)
                };
                if let Some(datetime) = date.and_hms_opt(hour, minute, second) {
                    return Some(datetime.and_utc().timestamp());
                }
            }
        }
    }
    None
}

fn document_date(metadata: &serde_json::Map<String, Value>) -> Option<i64> {
    for key in [
        "date",
        "created",
        "modified",
        "creation_date",
        "date_published",
        "dc:date",
    ] {
        match metadata.get(key) {
            Some(Value::String(text)) => {
                if let Some(timestamp) = parse_date_utc(text) {
                    return Some(timestamp);
                }
            }
            Some(Value::Number(number)) => {
                if let Some(seconds) = number.as_i64() {
                    return Some(if seconds > 10_000_000_000 {
                        seconds / 1000
                    } else {
                        seconds
                    });
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Text / document extraction
// ---------------------------------------------------------------------------

/// Extract content for one blob. Rich formats are written to a temporary
/// file so `crate::extract::extract_document` can dispatch on the extension;
/// plain text and unknown extensions are decoded as UTF-8.
pub(crate) fn extract_content(
    bytes: &[u8],
    extension: &str,
    label: &str,
    chunk_size: usize,
    overlap: usize,
) -> Result<ExtractedContent> {
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    if is_rich_document_extension(&extension) {
        let document = extract_document_bytes(bytes, &extension, label)?;
        let chunks = chunks_from_markdown(&document.markdown, &extension, chunk_size, overlap);
        return Ok(ExtractedContent {
            chunks,
            title: document.title,
            doc_date: document_date(&document.metadata),
            warnings: document.warnings,
        });
    }

    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| anyhow!("{label} is not valid UTF-8 (binary content?)"))?;
    let text = crate::util::strip_bom(&text);
    Ok(ExtractedContent {
        chunks: line_chunks(text, chunk_size, overlap),
        title: None,
        doc_date: None,
        warnings: Vec::new(),
    })
}

fn extract_document_bytes(
    bytes: &[u8],
    extension: &str,
    label: &str,
) -> Result<crate::extract::ExtractedDocument> {
    let directory = temp_dir("tbx-search-extract");
    fs::create_dir_all(&directory)
        .with_context(|| format!("create extraction temp dir {}", directory.display()))?;
    let file = directory.join(format!("document.{extension}"));
    let result = (|| -> Result<crate::extract::ExtractedDocument> {
        fs::write(&file, bytes).with_context(|| format!("write temporary {}", file.display()))?;
        extract_document(
            &file,
            &ExtractOptions {
                engine: ExtractEngine::Auto,
                ..ExtractOptions::default()
            },
        )
    })();
    let _ = fs::remove_file(&file);
    let _ = fs::remove_dir_all(&directory);
    result.with_context(|| format!("extract {label}"))
}

// ---------------------------------------------------------------------------
// Archives
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarZst,
    Gz,
}

pub(crate) fn archive_format(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if name.ends_with(".tar.zst") {
        Some(ArchiveFormat::TarZst)
    } else if name.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else if name.ends_with(".gz") {
        Some(ArchiveFormat::Gz)
    } else if name.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else {
        None
    }
}

pub(crate) fn archive_format_label(format: ArchiveFormat) -> &'static str {
    match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::Tar => "tar",
        ArchiveFormat::TarGz => "tar.gz",
        ArchiveFormat::TarZst => "tar.zst",
        ArchiveFormat::Gz => "gz",
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ArchiveEntryData {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Result of enumerating an archive. `all_names` contains every supported
/// entry name (even ones excluded by the extension filter) so stale cleanup
/// does not delete documents that merely fall outside the current filter.
#[derive(Debug, Clone, Default)]
pub(crate) struct ArchiveReadResult {
    pub selected: Vec<ArchiveEntryData>,
    pub all_names: Vec<String>,
    pub warnings: Vec<String>,
    /// A supported entry could not be read; the container should be retried
    /// on the next index instead of being marked up to date.
    pub entry_errors: bool,
    /// Enumeration stopped early (decompression limit or corrupt tail), so
    /// missing names must not be treated as removed.
    pub complete: bool,
}

fn sanitize_entry_name(raw: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for component in normalized.split('/') {
        match component {
            "" | "." => continue,
            ".." => return None,
            component => parts.push(component),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn entry_is_supported(name: &str) -> bool {
    let ext = extension_of_label(name);
    is_indexable_extension(&ext)
}

fn entry_is_selected(name: &str, ext_filter: Option<&[String]>) -> bool {
    let ext = extension_of_label(name);
    match ext_filter {
        Some(filter) => filter.iter().any(|candidate| candidate == &ext),
        None => is_indexable_extension(&ext),
    }
}

/// Read an archive and return selected entry bytes plus all supported entry
/// names. `ext_filter` restricts which entries are read (but not which are
/// enumerated). Limits are enforced per entry and cumulatively for selected
/// entries.
pub(crate) fn read_archive_entries(
    archive_path: &Path,
    archive_bytes: &[u8],
    format: ArchiveFormat,
    max_bytes: u64,
    ext_filter: Option<&[String]>,
) -> Result<ArchiveReadResult> {
    let mut result = ArchiveReadResult {
        complete: true,
        ..ArchiveReadResult::default()
    };
    match format {
        ArchiveFormat::Zip => {
            let mut archive = ZipArchive::new(Cursor::new(archive_bytes))
                .with_context(|| format!("open zip archive {}", archive_path.display()))?;
            let mut used: u64 = 0;
            for index in 0..archive.len() {
                let mut entry = match archive.by_index(index) {
                    Ok(entry) => entry,
                    Err(error) => {
                        result
                            .warnings
                            .push(format!("archive entry #{}: {error}", index + 1));
                        result.entry_errors = true;
                        continue;
                    }
                };
                if entry.is_dir() {
                    continue;
                }
                let raw_name = entry.name().to_string();
                let Some(name) = sanitize_entry_name(&raw_name) else {
                    result
                        .warnings
                        .push(format!("skipping unsafe archive entry '{raw_name}'"));
                    continue;
                };
                if !entry_is_supported(&name) {
                    continue;
                }
                result.all_names.push(name.clone());
                if !entry_is_selected(&name, ext_filter) {
                    continue;
                }
                if entry.size() > max_bytes {
                    result.warnings.push(format!(
                        "archive entry '{name}' is larger than the {max_bytes}-byte limit; skipped"
                    ));
                    continue;
                }
                let remaining = max_bytes.saturating_sub(used);
                let mut buffer = Vec::new();
                let read = entry
                    .by_ref()
                    .take(remaining.saturating_add(1))
                    .read_to_end(&mut buffer);
                match read {
                    Ok(_) if buffer.len() as u64 > remaining => {
                        result.warnings.push(format!(
                            "archive entry '{name}' exceeds the remaining {remaining}-byte archive limit; skipped"
                        ));
                    }
                    Ok(_) => {
                        used = used.saturating_add(buffer.len() as u64);
                        result.selected.push(ArchiveEntryData {
                            name,
                            bytes: buffer,
                        });
                    }
                    Err(error) => {
                        result
                            .warnings
                            .push(format!("archive entry '{name}': {error}"));
                        result.entry_errors = true;
                    }
                }
            }
        }
        ArchiveFormat::Tar | ArchiveFormat::TarGz | ArchiveFormat::TarZst => {
            let (tar_bytes, decompression_truncated) = match format {
                ArchiveFormat::Tar => (archive_bytes.to_vec(), false),
                ArchiveFormat::TarGz => {
                    let mut decoder = flate2::read::GzDecoder::new(Cursor::new(archive_bytes));
                    let mut decompressed = Vec::new();
                    decoder
                        .by_ref()
                        .take(max_bytes.saturating_add(1))
                        .read_to_end(&mut decompressed)
                        .with_context(|| {
                            format!("decompress gzip archive {}", archive_path.display())
                        })?;
                    let truncated = decompressed.len() as u64 > max_bytes;
                    if truncated {
                        decompressed.truncate(max_bytes as usize);
                        result.warnings.push(format!(
                            "archive decompressed data exceeds {max_bytes} bytes; remaining entries were not inspected"
                        ));
                    }
                    (decompressed, truncated)
                }
                ArchiveFormat::TarZst => {
                    let (decompressed, truncated) = zstd_decompress(archive_path, max_bytes)?;
                    if truncated {
                        result.warnings.push(format!(
                            "archive decompressed data exceeds {max_bytes} bytes; remaining entries were not inspected"
                        ));
                    }
                    (decompressed, truncated)
                }
                ArchiveFormat::Zip | ArchiveFormat::Gz => unreachable!(),
            };
            if decompression_truncated {
                result.complete = false;
            }
            let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
            let entries = match archive.entries() {
                Ok(entries) => entries,
                Err(error) => {
                    result.warnings.push(format!("read tar archive: {error}"));
                    result.entry_errors = true;
                    result.complete = false;
                    return Ok(result);
                }
            };
            let mut used: u64 = 0;
            for entry in entries {
                let mut entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        result.warnings.push(format!("read tar entry: {error}"));
                        result.entry_errors = true;
                        result.complete = false;
                        break;
                    }
                };
                let entry_type = entry.header().entry_type();
                if entry_type.is_dir() || !entry_type.is_file() {
                    continue;
                }
                let path = match entry.path() {
                    Ok(path) => path,
                    Err(error) => {
                        result.warnings.push(format!("tar entry path: {error}"));
                        result.entry_errors = true;
                        continue;
                    }
                };
                let Some(raw_name) = path.to_str().map(str::to_string) else {
                    result
                        .warnings
                        .push("skipping tar entry with a non-UTF-8 path".to_string());
                    continue;
                };
                let Some(name) = sanitize_entry_name(&raw_name) else {
                    result
                        .warnings
                        .push(format!("skipping unsafe tar entry '{raw_name}'"));
                    continue;
                };
                if !entry_is_supported(&name) {
                    continue;
                }
                result.all_names.push(name.clone());
                if !entry_is_selected(&name, ext_filter) {
                    continue;
                }
                let header_size = entry.header().size().unwrap_or(0);
                if header_size > max_bytes {
                    result.warnings.push(format!(
                        "archive entry '{name}' is larger than the {max_bytes}-byte limit; skipped"
                    ));
                    continue;
                }
                let remaining = max_bytes.saturating_sub(used);
                if header_size > remaining {
                    result.warnings.push(format!(
                        "archive entry '{name}' exceeds the remaining {remaining}-byte archive limit; skipped"
                    ));
                    continue;
                }
                let mut buffer = Vec::new();
                let read = entry
                    .by_ref()
                    .take(remaining.saturating_add(1))
                    .read_to_end(&mut buffer);
                match read {
                    Ok(_) if buffer.len() as u64 > remaining => {
                        result.warnings.push(format!(
                            "archive entry '{name}' exceeds the remaining {remaining}-byte archive limit; skipped"
                        ));
                    }
                    Ok(_) => {
                        used = used.saturating_add(buffer.len() as u64);
                        result.selected.push(ArchiveEntryData {
                            name,
                            bytes: buffer,
                        });
                    }
                    Err(error) => {
                        result
                            .warnings
                            .push(format!("archive entry '{name}': {error}"));
                        result.entry_errors = true;
                    }
                }
            }
        }
        ArchiveFormat::Gz => {
            let inner_name = gz_inner_name(archive_path);
            if inner_name.is_empty() {
                result
                    .warnings
                    .push("gzip archive has no usable inner file name".to_string());
                result.entry_errors = false;
                return Ok(result);
            }
            if entry_is_supported(&inner_name) {
                result.all_names.push(inner_name.clone());
                if entry_is_selected(&inner_name, ext_filter) {
                    let mut decoder = flate2::read::GzDecoder::new(Cursor::new(archive_bytes));
                    let mut decompressed = Vec::new();
                    decoder
                        .by_ref()
                        .take(max_bytes.saturating_add(1))
                        .read_to_end(&mut decompressed)
                        .with_context(|| {
                            format!("decompress gzip archive {}", archive_path.display())
                        })?;
                    if decompressed.len() as u64 > max_bytes {
                        result.warnings.push(format!(
                            "gzip entry '{inner_name}' exceeds the {max_bytes}-byte limit; skipped"
                        ));
                    } else {
                        result.selected.push(ArchiveEntryData {
                            name: inner_name,
                            bytes: decompressed,
                        });
                    }
                }
            }
        }
    }
    Ok(result)
}

fn gz_inner_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".gz") && name.len() > 3 {
        name[..name.len() - 3].to_string()
    } else {
        name
    }
}

fn zstd_decompress(path: &Path, max_bytes: u64) -> Result<(Vec<u8>, bool)> {
    let binary = which("zstd").ok_or_else(|| {
        anyhow!("zstd executable not found; install zstd to index .tar.zst archives")
    })?;
    let mut child = Command::new(binary)
        .arg("-dc")
        .arg("--")
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("run zstd on {}", path.display()))?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("zstd produced no stdout pipe"))?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut output)
        .with_context(|| format!("read zstd output for {}", path.display()))?;
    let truncated = output.len() as u64 > max_bytes;
    if truncated {
        output.truncate(max_bytes as usize);
        let _ = child.kill();
    }
    let status = child.wait()?;
    if !truncated && !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        bail!("zstd failed for {}: {}", path.display(), stderr.trim());
    }
    Ok((output, truncated))
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct SqliteExtract {
    pub chunks: Vec<ChunkSeed>,
    pub warnings: Vec<String>,
    pub tables: usize,
    pub timed_out: bool,
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Extract text/numeric cells from every user table of a SQLite database.
///
/// Each `(table, column)` is chunked as one stream, so a chunk spanning rows
/// records the first row id in `row_id`. BLOB-declared columns and BLOB values
/// are skipped. Rows are capped per table and the whole scan observes a wall
/// clock timeout. Only `charset`-text columns and numeric values are indexed;
/// this is a text search aid, not a structured database query engine.
pub(crate) fn extract_sqlite(
    path: &Path,
    chunk_size: usize,
    overlap: usize,
    max_rows: usize,
    timeout_seconds: u64,
) -> Result<SqliteExtract> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("open SQLite database {}", path.display()))?;
    let timeout = Duration::from_secs(timeout_seconds.max(1));
    let _ = conn.busy_timeout(timeout);
    let deadline = Instant::now() + timeout;

    let mut extract = SqliteExtract {
        chunks: Vec::new(),
        warnings: Vec::new(),
        tables: 0,
        timed_out: false,
    };

    let mut table_statement = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .context("list SQLite tables")?;
    let table_names: Vec<String> = table_statement
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(|row| row.ok())
        .collect();

    let row_limit = max_rows.min(i64::MAX as usize) as i64;
    'tables: for table in table_names {
        if Instant::now() >= deadline {
            extract.timed_out = true;
            extract.warnings.push(format!(
                "SQLite scan exceeded {timeout_seconds}s; remaining tables skipped"
            ));
            break;
        }
        let pragma = format!("PRAGMA table_info({})", quote_identifier(&table));
        let columns: Vec<(String, String)> =
            match conn.prepare(&pragma).and_then(|mut statement| {
                let rows = statement.query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })?;
                Ok(rows.filter_map(|row| row.ok()).collect())
            }) {
                Ok(columns) => columns,
                Err(error) => {
                    extract.warnings.push(format!(
                        "SQLite table '{table}': cannot inspect columns: {error}"
                    ));
                    continue;
                }
            };
        let columns: Vec<(String, String)> = columns
            .into_iter()
            .filter(|(_, declared)| !declared.to_ascii_uppercase().contains("BLOB"))
            .collect();
        if columns.is_empty() {
            continue;
        }
        extract.tables += 1;

        let has_rowid_name = columns.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("rowid")
                || name.eq_ignore_ascii_case("_rowid_")
                || name.eq_ignore_ascii_case("oid")
        });
        let column_list = columns
            .iter()
            .map(|(name, _)| quote_identifier(name))
            .collect::<Vec<_>>()
            .join(", ");
        let table_quoted = quote_identifier(&table);
        let with_rowid = !has_rowid_name;
        let primary_sql = if with_rowid {
            format!("SELECT rowid, {column_list} FROM {table_quoted} LIMIT ?1")
        } else {
            format!("SELECT {column_list} FROM {table_quoted} LIMIT ?1")
        };
        let fallback_sql = format!("SELECT {column_list} FROM {table_quoted} LIMIT ?1");

        let (mut statement, use_rowid) = match conn.prepare(&primary_sql) {
            Ok(statement) => (statement, with_rowid),
            Err(error) if with_rowid => match conn.prepare(&fallback_sql) {
                Ok(statement) => (statement, false),
                Err(_) => {
                    extract
                        .warnings
                        .push(format!("SQLite table '{table}': {error}"));
                    continue;
                }
            },
            Err(error) => {
                extract
                    .warnings
                    .push(format!("SQLite table '{table}': {error}"));
                continue;
            }
        };

        let mut values_by_column: Vec<Vec<(Option<i64>, String)>> = vec![Vec::new(); columns.len()];
        let mut rows = match statement.query(params![row_limit]) {
            Ok(rows) => rows,
            Err(error) => {
                extract
                    .warnings
                    .push(format!("SQLite table '{table}': {error}"));
                continue;
            }
        };
        let mut row_number = 0usize;
        loop {
            if Instant::now() >= deadline {
                extract.timed_out = true;
                extract.warnings.push(format!(
                    "SQLite scan exceeded {timeout_seconds}s while reading table '{table}'"
                ));
                break 'tables;
            }
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(error) => {
                    extract
                        .warnings
                        .push(format!("SQLite table '{table}': {error}"));
                    break;
                }
            };
            row_number += 1;
            let (row_id, offset_index) = if use_rowid {
                (
                    Some(row.get::<_, i64>(0).unwrap_or(row_number as i64)),
                    1usize,
                )
            } else {
                (Some(row_number as i64), 0usize)
            };
            for (column_index, (_, _)) in columns.iter().enumerate() {
                let value: SqlValue = match row.get(offset_index + column_index) {
                    Ok(value) => value,
                    Err(error) => {
                        extract.warnings.push(format!(
                            "SQLite table '{table}', column '{}': {error}",
                            columns[column_index].0
                        ));
                        continue;
                    }
                };
                let text = match value {
                    SqlValue::Text(text) => Some(text),
                    SqlValue::Integer(number) => Some(number.to_string()),
                    SqlValue::Real(number) => Some(number.to_string()),
                    SqlValue::Null | SqlValue::Blob(_) => None,
                };
                if let Some(text) = text {
                    let text = text.trim();
                    if !text.is_empty() {
                        values_by_column[column_index].push((row_id, text.to_string()));
                    }
                }
            }
        }

        for (column_index, (column, _)) in columns.iter().enumerate() {
            let values = &values_by_column[column_index];
            if values.is_empty() {
                continue;
            }
            let mut joined = String::new();
            let mut starts = Vec::with_capacity(values.len());
            let mut row_ids = Vec::with_capacity(values.len());
            let mut char_count = 0usize;
            for (row_id, text) in values {
                starts.push(char_count);
                row_ids.push(*row_id);
                joined.push_str(text);
                char_count += text.chars().count();
                joined.push('\n');
                char_count += 1;
            }
            for span in chunk_text_spans(&joined, chunk_size, overlap) {
                let value_index = starts
                    .partition_point(|start| *start <= span.start)
                    .saturating_sub(1);
                extract.chunks.push(ChunkSeed {
                    text: span.text,
                    page: None,
                    line_start: None,
                    line_end: None,
                    offset: Some(span.start as i64),
                    table: Some(table.clone()),
                    column: Some(column.clone()),
                    row_id: row_ids.get(value_index).copied().flatten(),
                });
            }
        }
    }
    Ok(extract)
}

// ---------------------------------------------------------------------------
// Git
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct GitFileList {
    pub files: Vec<String>,
    pub invalid_names: usize,
}

fn git_command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo);
    command
}

fn ensure_git() -> Result<()> {
    if which("git").is_none() {
        bail!("git executable not found; install git to index a repository");
    }
    Ok(())
}

fn git_error(output: &std::process::Output, context: &str) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!("{context} (git exited with {})", output.status)
    } else {
        format!("{context}: {stderr}")
    }
}

/// Resolve a revision to a full commit hash. User input is passed as one
/// argument (never through a shell) and revisions starting with `-` are
/// rejected so they cannot be parsed as git options.
pub(crate) fn git_resolve_revision(repo: &Path, revision: &str) -> Result<String> {
    ensure_git()?;
    let revision = revision.trim();
    if revision.is_empty() {
        bail!("git revision must not be empty");
    }
    if revision.starts_with('-') {
        bail!("invalid git revision '{revision}'");
    }
    let spec = format!("{revision}^{{commit}}");
    let output = git_command(repo)
        .args(["rev-parse", "--verify"])
        .arg(&spec)
        .output()
        .with_context(|| format!("run git in {}", repo.display()))?;
    if !output.status.success() {
        bail!(
            "{}",
            git_error(
                &output,
                &format!("resolve git revision '{revision}' in {}", repo.display())
            )
        );
    }
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if commit.len() < 40 || commit.len() > 64 || !commit.chars().all(|ch| ch.is_ascii_hexdigit()) {
        bail!("git revision '{revision}' resolved to an unexpected object id '{commit}'");
    }
    Ok(commit)
}

pub(crate) fn git_commit_time(repo: &Path, commit: &str) -> Result<i64> {
    let output = git_command(repo)
        .args(["show", "-s", "--format=%ct"])
        .arg(commit)
        .output()
        .with_context(|| format!("run git in {}", repo.display()))?;
    if !output.status.success() {
        bail!("{}", git_error(&output, "read git commit timestamp"));
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<i64>()
        .context("parse git commit timestamp")
}

/// List tracked files at HEAD (`git ls-files -z`) or at another revision
/// (`git ls-tree -r -z --name-only <commit>`). Renames/deletions that are not
/// committed are ignored because indexing targets the committed tree.
pub(crate) fn git_list_files(repo: &Path, revision: &str, commit: &str) -> Result<GitFileList> {
    ensure_git()?;
    let output = if revision.trim() == "HEAD" {
        git_command(repo)
            .args(["ls-files", "-z"])
            .output()
            .with_context(|| format!("run git in {}", repo.display()))?
    } else {
        git_command(repo)
            .args(["ls-tree", "-r", "-z", "--name-only"])
            .arg(commit)
            .output()
            .with_context(|| format!("run git in {}", repo.display()))?
    };
    if !output.status.success() {
        bail!("{}", git_error(&output, "list git files"));
    }
    let mut list = GitFileList::default();
    for part in output.stdout.split(|byte| *byte == 0) {
        if part.is_empty() {
            continue;
        }
        match std::str::from_utf8(part) {
            Ok(path) => list.files.push(path.to_string()),
            Err(_) => list.invalid_names += 1,
        }
    }
    list.files.sort();
    list.files.dedup();
    Ok(list)
}

/// Read one file blob from a commit (`git show <commit>:<path>`).
pub(crate) fn git_show(repo: &Path, commit: &str, path: &str) -> Result<Vec<u8>> {
    let output = git_command(repo)
        .arg("show")
        .arg(format!("{commit}:{path}"))
        .output()
        .with_context(|| format!("run git in {}", repo.display()))?;
    if !output.status.success() {
        bail!(
            "{}",
            git_error(&output, &format!("read git object {commit}:{path}"))
        );
    }
    Ok(output.stdout)
}

/// Convert a repo-relative path into the document path stored by the indexer.
pub(crate) fn git_document_path(repo: &Path, relative: &str) -> String {
    repo.join(relative).to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn line_chunks_capture_line_and_offset_locations() {
        let text = "alpha\nbeta\ngamma\ndelta\n";
        let chunks = line_chunks(text, 12, 0);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].text, "alpha\nbeta\ng");
        assert_eq!(chunks[0].line_start, Some(1));
        assert_eq!(chunks[0].line_end, Some(3));
        assert_eq!(chunks[0].offset, Some(0));
        assert_eq!(chunks[1].text, "amma\ndelta\n");
        assert_eq!(chunks[1].line_start, Some(3));
        assert_eq!(chunks[1].offset, Some(12));
        assert_eq!(
            format_location("notes.txt", None, Some(1), Some(3), Some(0), None, None),
            "notes.txt#L1-3"
        );
        assert_eq!(
            format_location("notes.txt", None, Some(4), Some(4), None, None, None),
            "notes.txt#L4"
        );
    }

    #[test]
    fn pdf_page_markers_split_chunks_with_page_numbers() {
        let markdown =
            "<!-- page 1 -->\n\nfirst page text\n\n<!-- page 2 -->\n\nsecond page text\n";
        let chunks = chunks_from_markdown(markdown, "pdf", 100, 0);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].page, Some(1));
        assert_eq!(chunks[0].text, "first page text");
        assert_eq!(chunks[0].offset, Some(17));
        assert_eq!(chunks[1].page, Some(2));
        assert_eq!(chunks[1].text, "second page text");
        assert_eq!(chunks[1].line_start, Some(7));
        assert_eq!(
            format_location("paper.pdf", Some(2), Some(7), Some(8), None, None, None),
            "paper.pdf#page/2"
        );
    }

    #[test]
    fn unicode_line_and_offset_chunks_are_char_based() {
        let text = "héllo\nwörld\n";
        let chunks = line_chunks(text, 6, 0);
        assert_eq!(chunks[0].text, "héllo\n");
        assert_eq!(chunks[0].offset, Some(0));
        assert_eq!(chunks[1].text, "wörld\n");
        assert_eq!(chunks[1].offset, Some(6));
        assert_eq!(chunks[1].line_start, Some(2));
    }

    #[test]
    fn sqlite_extracts_text_and_numbers_and_skips_blobs() {
        let directory = std::env::temp_dir().join(format!(
            "tbx-search-sqlite-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let db = directory.join("data.sqlite");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT, score REAL, payload BLOB);
                 INSERT INTO notes (title, score, payload) VALUES ('first note', 1.5, X'00FF');
                 INSERT INTO notes (title, score, payload) VALUES ('second note', 2.5, X'0102');",
            )
            .unwrap();
        }
        let extract = extract_sqlite(&db, 1000, 0, 100, 10).unwrap();
        assert_eq!(extract.tables, 1);
        assert!(extract.warnings.is_empty());
        let title = extract
            .chunks
            .iter()
            .find(|chunk| chunk.column.as_deref() == Some("title"))
            .unwrap();
        assert_eq!(title.table.as_deref(), Some("notes"));
        assert!(title.text.contains("first note"));
        assert!(title.text.contains("second note"));
        assert_eq!(title.row_id, Some(1));
        let score = extract
            .chunks
            .iter()
            .find(|chunk| chunk.column.as_deref() == Some("score"))
            .unwrap();
        assert!(score.text.contains("1.5"));
        assert!(!extract
            .chunks
            .iter()
            .any(|chunk| chunk.column.as_deref() == Some("payload")));
        assert_eq!(
            format_location(
                "data.sqlite",
                None,
                None,
                None,
                score.offset,
                score.table.as_deref(),
                score.column.as_deref()
            ),
            "data.sqlite#notes/score"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn date_parsing_accepts_common_document_formats() {
        assert_eq!(parse_date_utc("2024-01-02"), Some(1704153600));
        assert_eq!(
            parse_date_utc("Tue, 2 Jan 2024 03:04:05 +0000"),
            Some(1704164645)
        );
        assert_eq!(parse_date_utc("D:20240102030405Z"), Some(1704164645));
        assert_eq!(parse_date_utc("not a date"), None);
    }

    #[test]
    fn gz_inner_name_strips_suffix() {
        assert_eq!(gz_inner_name(Path::new("/tmp/note.txt.gz")), "note.txt");
        // `.tgz` is handled as a tar.gz archive, so the single-file gzip
        // helper only ever strips the `.gz` suffix.
        assert_eq!(gz_inner_name(Path::new("archive.gz")), "archive");
    }

    #[test]
    fn archive_readers_handle_tar_tar_gz_and_single_gz() {
        let data = b"tar rust notes\n";
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "docs/inside.txt", &data[..])
            .unwrap();
        let tar_bytes = builder.into_inner().unwrap();

        let read = read_archive_entries(
            Path::new("test.tar"),
            &tar_bytes,
            ArchiveFormat::Tar,
            8192,
            None,
        )
        .unwrap();
        assert!(read.complete);
        assert_eq!(read.selected.len(), 1);
        assert_eq!(read.selected[0].name, "docs/inside.txt");
        assert_eq!(read.selected[0].bytes, data);
        assert_eq!(read.all_names, vec!["docs/inside.txt".to_string()]);

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        let tar_gz_bytes = encoder.finish().unwrap();
        let read = read_archive_entries(
            Path::new("test.tar.gz"),
            &tar_gz_bytes,
            ArchiveFormat::TarGz,
            8192,
            None,
        )
        .unwrap();
        assert!(read.complete);
        assert_eq!(read.selected.len(), 1);
        assert_eq!(read.selected[0].name, "docs/inside.txt");
        assert_eq!(read.selected[0].bytes, data);

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(b"single gzip rust note\n").unwrap();
        let gz_bytes = encoder.finish().unwrap();
        let read = read_archive_entries(
            Path::new("note.txt.gz"),
            &gz_bytes,
            ArchiveFormat::Gz,
            1024,
            None,
        )
        .unwrap();
        assert_eq!(read.selected.len(), 1);
        assert_eq!(read.selected[0].name, "note.txt");
        assert_eq!(read.selected[0].bytes, b"single gzip rust note\n");

        // The per-entry gzip limit applies to the uncompressed bytes.
        let read = read_archive_entries(
            Path::new("note.txt.gz"),
            &gz_bytes,
            ArchiveFormat::Gz,
            4,
            None,
        )
        .unwrap();
        assert!(read.selected.is_empty());
        assert!(read
            .warnings
            .iter()
            .any(|warning| warning.contains("limit")));
    }
}
