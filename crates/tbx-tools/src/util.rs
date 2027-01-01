//! Small shared helpers used by several tools.

use anyhow::{bail, Context as _, Result};
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a unique temporary file name next to `target`.
pub fn sibling_temp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "tbx".to_string());
    let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    target.with_file_name(format!(".{name}.tbx-tmp-{}-{id}", std::process::id()))
}

/// Create the parent directory of `path`, if any.
pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create directory {}", parent.display()))?;
        }
    }
    Ok(())
}

/// Write a file atomically: write a sibling temp file, flush, then rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure_parent(path)?;
    let temp = sibling_temp_path(path);
    let result = (|| -> Result<()> {
        let mut file = fs::File::create(&temp)
            .with_context(|| format!("create temporary file {}", temp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("write {}", temp.display()))?;
        file.flush()
            .with_context(|| format!("flush {}", temp.display()))?;
        fs::rename(&temp, path)
            .with_context(|| format!("replace {} (from {})", path.display(), temp.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Reject an existing output unless overwriting was requested.
pub fn check_output(path: &Path, overwrite: bool) -> Result<()> {
    if path.exists() && !overwrite {
        bail!(
            "{} already exists (use --overwrite to replace it)",
            path.display()
        );
    }
    Ok(())
}

/// Parse a comma-separated extension list, lowercasing and stripping dots.
pub fn parse_extensions(values: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    for value in values {
        for part in value.split(',') {
            let part = part.trim().trim_start_matches('.').to_ascii_lowercase();
            if !part.is_empty() && !result.contains(&part) {
                result.push(part);
            }
        }
    }
    result
}

/// Lowercase extension without the leading dot.
pub fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|ext| ext.to_ascii_lowercase())
}

/// Parse a page specification such as `1-3,5,8-` into 1-based page numbers.
pub fn parse_page_range(spec: &str, total: usize) -> Result<Vec<usize>> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok((1..=total).collect());
    }
    let mut pages = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            let start: usize = start
                .trim()
                .parse()
                .with_context(|| format!("invalid page range '{part}'"))?;
            let end: usize = if end.trim().is_empty() {
                total
            } else {
                end.trim()
                    .parse()
                    .with_context(|| format!("invalid page range '{part}'"))?
            };
            if start == 0 || end == 0 || start > end {
                bail!("invalid page range '{part}'");
            }
            let end = end.min(total);
            for page in start..=end {
                if page <= total {
                    pages.push(page);
                }
            }
        } else {
            let page: usize = part
                .parse()
                .with_context(|| format!("invalid page '{part}'"))?;
            if page == 0 {
                bail!("pages are 1-based; got 0");
            }
            if page <= total {
                pages.push(page);
            }
        }
    }
    pages.sort_unstable();
    pages.dedup();
    if pages.is_empty() {
        bail!("page selection '{spec}' matches no page (document has {total} page(s))");
    }
    Ok(pages)
}

/// Read all of stdin as UTF-8.
pub fn read_stdin_string() -> Result<String> {
    let mut buffer = Vec::new();
    std::io::stdin()
        .read_to_end(&mut buffer)
        .context("read stdin")?;
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// Locate an executable on PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains(std::path::MAIN_SEPARATOR) || name.contains('/') {
        let path = PathBuf::from(name);
        return path.is_file().then_some(path);
    }
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Run a command and capture stdout/stderr, with a clear error on failure.
pub fn run_command(command: &mut Command, label: &str) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("failed to run {label}"))?;
    Ok(output)
}

/// Run a command and require success, returning stdout as text.
pub fn run_command_ok(command: &mut Command, label: &str) -> Result<String> {
    let output = run_command(command, label)?;
    if !output.status.success() {
        bail!(
            "{label} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// First line of `binary --version` (or a fallback flag), if the binary exists.
pub fn binary_version(binary: &str) -> Option<(PathBuf, Option<String>)> {
    let path = which(binary)?;
    for flag in ["--version", "-version", "-V", "version"] {
        let output = Command::new(&path)
            .arg(flag)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if output.status.success() || !output.stdout.is_empty() {
            let text = String::from_utf8_lossy(&output.stdout);
            let line = text
                .lines()
                .chain(String::from_utf8_lossy(&output.stderr).lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_string);
            return Some((path, line));
        }
    }
    Some((path, None))
}

/// A per-run unique directory below the system temp directory.
pub fn temp_dir(prefix: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut dir = std::env::temp_dir();
    dir.push(format!("tbx-{prefix}-{}-{id}", std::process::id()));
    dir
}

/// Format bytes for humans.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Join a URL with a possibly relative reference (best effort).
pub fn join_url(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return reference.to_string();
    }
    if reference.starts_with("//") {
        let scheme = base
            .split_once("://")
            .map(|(scheme, _)| scheme)
            .unwrap_or("http");
        return format!("{scheme}:{reference}");
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if reference.starts_with('/') {
        return format!("{scheme}://{authority}{reference}");
    }
    let base_path = format!("/{path}");
    let mut segments: Vec<&str> = base_path.split('/').collect();
    segments.pop();
    for segment in reference.split('/') {
        match segment {
            ".." => {
                if segments.len() > 1 {
                    segments.pop();
                }
            }
            "." | "" => {}
            other => segments.push(other),
        }
    }
    format!("{scheme}://{authority}{}", segments.join("/"))
}

/// Normalize a relative archive/OPF path (rejecting escapes).
pub fn normalize_relative(base_dir: &str, href: &str) -> Option<String> {
    let href = href.split('#').next().unwrap_or(href);
    let href = href.split('?').next().unwrap_or(href);
    let decoded = percent_decode(href);
    let mut segments: Vec<&str> = base_dir
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    Some(segments.join("/"))
}

/// Percent-decode a URL/path component.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("zz"),
                16,
            ) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sanitize a file stem into a portable artifact name.
pub fn safe_stem(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "document".to_string());
    let cleaned: String = stem
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty() {
        "document".to_string()
    } else {
        cleaned
    }
}

/// Whether an input begins with a UTF-8 byte-order mark (strip it).
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ranges_parse_and_clamp() {
        assert_eq!(parse_page_range("1-3,5", 10).unwrap(), vec![1, 2, 3, 5]);
        assert_eq!(parse_page_range("2-", 4).unwrap(), vec![2, 3, 4]);
        assert_eq!(parse_page_range("1-99", 3).unwrap(), vec![1, 2, 3]);
        assert!(parse_page_range("0", 3).is_err());
        assert!(parse_page_range("5-2", 10).is_err());
    }

    #[test]
    fn url_join_handles_relative_references() {
        assert_eq!(
            join_url("https://example.com/docs/page.html", "a/b.html"),
            "https://example.com/docs/a/b.html"
        );
        assert_eq!(
            join_url("https://example.com/docs/page.html", "../x"),
            "https://example.com/x"
        );
        assert_eq!(
            join_url("https://example.com/docs/page.html", "/root"),
            "https://example.com/root"
        );
        assert_eq!(
            join_url("https://example.com/docs/page.html", "https://other.test/"),
            "https://other.test/"
        );
    }

    #[test]
    fn relative_paths_stay_inside_base() {
        assert_eq!(
            normalize_relative("OEBPS/text", "../images/a.png").as_deref(),
            Some("OEBPS/images/a.png")
        );
        assert_eq!(normalize_relative("a", "../../secret"), None);
    }

    #[test]
    fn atomic_write_replaces_file() {
        let dir = temp_dir("util-atomic");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.txt");
        write_atomic(&target, b"one").unwrap();
        write_atomic(&target, b"two").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");
        let _ = fs::remove_dir_all(&dir);
    }
}
