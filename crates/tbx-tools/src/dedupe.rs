use clap::Args;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use tbx_core::{json_ok, Context, Tool};
use walkdir::WalkDir;

#[derive(Args, Debug, Clone)]
pub struct DedupeArgs {
    /// Minimum file size to consider (e.g. 100, 500K, 1M, 1G)
    #[arg(long, default_value = "0", value_parser = parse_size)]
    pub min_size: u64,

    /// Recurse into subdirectories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Only consider files with these extensions (comma-separated, case-insensitive)
    #[arg(long, value_delimiter = ',')]
    pub ext: Vec<String>,

    /// Move duplicate files (keeping the first of each group) into DIR
    #[arg(long, value_name = "DIR", conflicts_with = "delete")]
    pub move_to: Option<PathBuf>,

    /// Delete duplicate files (keeping the first of each group).
    /// Requires both --apply and --yes; otherwise only a preview is shown.
    #[arg(long)]
    pub delete: bool,

    /// Confirm deletion (required with --delete)
    #[arg(long)]
    pub yes: bool,

    /// Actually perform the action (without this: preview only)
    #[arg(long)]
    pub apply: bool,

    /// Files or directories to scan
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
}

pub struct DedupeTool {
    pub args: DedupeArgs,
}

/// A set of files sharing the same content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: u64,
    pub files: Vec<PathBuf>,
}

impl Tool for DedupeTool {
    fn name(&self) -> &'static str {
        "dedupe"
    }
    fn description(&self) -> &'static str {
        "Find duplicate files by content hash (blake3)"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        if self.args.delete && self.args.move_to.is_some() {
            anyhow::bail!("--delete and --move-to cannot be used together");
        }

        let files = collect_files(
            &self.args.paths,
            self.args.recursive,
            &self.args.ext,
            self.args.min_size,
        )?;
        let groups = find_duplicates(&files, ctx)?;

        if groups.is_empty() {
            emit_report(ctx, &groups);
            return Ok(());
        }

        let delete_ready = self.args.delete && self.args.apply && self.args.yes && !ctx.dry_run;
        let move_ready = self.args.move_to.is_some() && self.args.apply && !ctx.dry_run;

        if self.args.delete && !delete_ready {
            let message = if ctx.dry_run {
                "Preview only: --delete is ignored because --dry-run is active; nothing will be deleted.".to_string()
            } else {
                let missing = if !self.args.apply && !self.args.yes {
                    "requires both --apply and --yes"
                } else if !self.args.apply {
                    "requires --apply"
                } else {
                    "requires --yes"
                };
                format!("Preview only: --delete {missing}; nothing will be deleted.")
            };
            report_message(ctx, &message);
        }

        if let Some(dir) = &self.args.move_to {
            if !move_ready {
                let message = if ctx.dry_run {
                    format!(
                        "Preview only: --move-to {} is ignored because --dry-run is active; nothing will be moved.",
                        dir.display()
                    )
                } else {
                    format!(
                        "Preview only: --move-to {} requires --apply; nothing will be moved.",
                        dir.display()
                    )
                };
                report_message(ctx, &message);
            }
        }

        emit_report(ctx, &groups);

        if delete_ready {
            let (deleted, failed) = delete_duplicates(ctx, &groups);
            if !ctx.json {
                if failed == 0 {
                    ctx.say(&format!("Deleted {deleted} duplicate(s)."));
                } else {
                    ctx.say(&format!(
                        "Deleted {deleted} duplicate(s), {failed} failure(s)."
                    ));
                }
            }
            if failed > 0 && !ctx.continue_on_error_flag() {
                anyhow::bail!(
                    "aborted: {failed} operation(s) failed (use --continue-on-error to keep going)"
                );
            }
        } else if move_ready {
            if let Some(dir) = &self.args.move_to {
                let (moved, failed) = move_duplicates(ctx, &groups, dir)?;
                if !ctx.json {
                    if failed == 0 {
                        ctx.say(&format!("Moved {moved} duplicate(s) to {}.", dir.display()));
                    } else {
                        ctx.say(&format!(
                            "Moved {moved} duplicate(s) to {}, {failed} failure(s).",
                            dir.display()
                        ));
                    }
                }
                if failed > 0 && !ctx.continue_on_error_flag() {
                    anyhow::bail!(
                        "aborted: {failed} operation(s) failed (use --continue-on-error to keep going)"
                    );
                }
            }
        }

        Ok(())
    }
}

/// Parse a human-readable size such as `100`, `500K`, `2M`, `1G`.
fn parse_size(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("size must not be empty".to_string());
    }

    let digits_end = trimmed
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit())
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    if digits_end == 0 {
        return Err(format!(
            "invalid size '{input}': expected a number optionally followed by K, M, G, or T"
        ));
    }

    let number: u64 = trimmed[..digits_end]
        .parse()
        .map_err(|_| format!("invalid size '{input}': number is too large"))?;
    let unit = trimmed[digits_end..].trim().to_ascii_lowercase();
    let multiplier: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024_u64 * 1024 * 1024 * 1024,
        _ => {
            return Err(format!(
                "invalid size unit '{unit}' in '{input}' (expected K, M, G, or T)"
            ))
        }
    };

    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("size '{input}' is too large"))
}

fn collect_files(
    paths: &[PathBuf],
    recursive: bool,
    ext_filter: &[String],
    min_size: u64,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_file() {
            maybe_push(path, ext_filter, min_size, &mut files);
        } else if path.is_dir() {
            if recursive {
                for entry in WalkDir::new(path).into_iter().filter_map(|e| e.ok()) {
                    if entry.file_type().is_file() {
                        maybe_push(entry.path(), ext_filter, min_size, &mut files);
                    }
                }
            } else {
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    if entry.file_type()?.is_file() {
                        maybe_push(&entry.path(), ext_filter, min_size, &mut files);
                    }
                }
            }
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn maybe_push(path: &Path, ext_filter: &[String], min_size: u64, files: &mut Vec<PathBuf>) {
    if !matches_ext(path, ext_filter) {
        return;
    }
    if let Ok(metadata) = fs::metadata(path) {
        if metadata.len() >= min_size {
            files.push(path.to_path_buf());
        }
    }
}

fn matches_ext(path: &Path, filter: &[String]) -> bool {
    if filter.is_empty() {
        return true;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => filter
            .iter()
            .any(|f| f.trim().trim_start_matches('.').eq_ignore_ascii_case(ext)),
        None => false,
    }
}

struct HashedFile {
    path: PathBuf,
    size: u64,
    hash: String,
}

fn find_duplicates(files: &[PathBuf], ctx: &Context) -> anyhow::Result<Vec<DuplicateGroup>> {
    let pb = if files.len() > 1 && !ctx.quiet {
        Some(tbx_core::progress_bar(files.len() as u64))
    } else {
        None
    };

    let results: Vec<Result<HashedFile, (PathBuf, String)>> = files
        .par_iter()
        .map(|path| {
            let outcome = fs::metadata(path)
                .map_err(|e| anyhow::anyhow!("failed to read metadata: {e}"))
                .and_then(|metadata| {
                    hash_file(path).map(|hash| HashedFile {
                        path: path.clone(),
                        size: metadata.len(),
                        hash,
                    })
                });
            if let Some(pb) = &pb {
                pb.inc(1);
            }
            outcome.map_err(|e| (path.clone(), e.to_string()))
        })
        .collect();

    if let Some(pb) = &pb {
        pb.finish_and_clear();
    }

    let mut by_hash: HashMap<String, (u64, Vec<PathBuf>)> = HashMap::new();
    for result in results {
        match result {
            Ok(file) => {
                let entry = by_hash
                    .entry(file.hash)
                    .or_insert_with(|| (file.size, Vec::new()));
                entry.1.push(file.path);
            }
            Err((path, error)) => report_message(
                ctx,
                &format!("warning: skipping {}: {error}", path.display()),
            ),
        }
    }

    let mut groups: Vec<DuplicateGroup> = by_hash
        .into_iter()
        .filter(|(_, (_, files))| files.len() > 1)
        .map(|(hash, (size, mut files))| {
            files.sort();
            DuplicateGroup { hash, size, files }
        })
        .collect();
    groups.sort_by(|a, b| a.hash.cmp(&b.hash));
    Ok(groups)
}

fn hash_file(path: &Path) -> anyhow::Result<String> {
    let file =
        File::open(path).map_err(|e| anyhow::anyhow!("failed to open {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn delete_duplicates(ctx: &Context, groups: &[DuplicateGroup]) -> (usize, usize) {
    let mut deleted = 0usize;
    let mut failed = 0usize;

    'outer: for group in groups {
        for path in group.files.iter().skip(1) {
            match fs::remove_file(path) {
                Ok(()) => {
                    deleted += 1;
                    ctx.detail(&format!("deleted {}", path.display()));
                }
                Err(e) => {
                    failed += 1;
                    report_message(ctx, &format!("failed to delete {}: {e}", path.display()));
                    if !ctx.continue_on_error_flag() {
                        break 'outer;
                    }
                }
            }
        }
    }

    (deleted, failed)
}

fn move_duplicates(
    ctx: &Context,
    groups: &[DuplicateGroup],
    dir: &Path,
) -> anyhow::Result<(usize, usize)> {
    fs::create_dir_all(dir)
        .map_err(|e| anyhow::anyhow!("failed to create {}: {e}", dir.display()))?;

    let mut reserved: HashSet<PathBuf> = HashSet::new();
    let mut moved = 0usize;
    let mut failed = 0usize;

    'outer: for group in groups {
        for source in group.files.iter().skip(1) {
            let target = unique_target(dir, source, &mut reserved);
            match fs::rename(source, &target) {
                Ok(()) => {
                    moved += 1;
                    ctx.detail(&format!(
                        "moved {} -> {}",
                        source.display(),
                        target.display()
                    ));
                }
                Err(e) => {
                    failed += 1;
                    report_message(ctx, &format!("failed to move {}: {e}", source.display()));
                    if !ctx.continue_on_error_flag() {
                        break 'outer;
                    }
                }
            }
        }
    }

    Ok((moved, failed))
}

/// Pick a destination inside `dir` preserving the file name, adding `-1`, `-2`, ...
/// before the extension when needed to avoid collision with existing or reserved paths.
fn unique_target(dir: &Path, source: &Path, reserved: &mut HashSet<PathBuf>) -> PathBuf {
    let original = source
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    let mut candidate = dir.join(&original);

    if candidate.exists() || reserved.contains(&candidate) {
        let stem = source
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extension = source.extension().map(|e| e.to_string_lossy().into_owned());
        let mut counter = 1u64;
        loop {
            let name = match &extension {
                Some(ext) => format!("{stem}-{counter}.{ext}"),
                None => format!("{stem}-{counter}"),
            };
            candidate = dir.join(name);
            if !candidate.exists() && !reserved.contains(&candidate) {
                break;
            }
            counter += 1;
        }
    }

    reserved.insert(candidate.clone());
    candidate
}

fn emit_report(ctx: &Context, groups: &[DuplicateGroup]) {
    if ctx.json {
        for group in groups {
            let value: serde_json::Value =
                serde_json::from_str(&json_line(group)).expect("dedupe JSON line must be valid");
            json_ok(&value);
        }
        return;
    }

    if groups.is_empty() {
        ctx.say("No duplicates found.");
        return;
    }

    let redundant: usize = groups.iter().map(|g| g.files.len() - 1).sum();
    ctx.say(&format!(
        "{} duplicate group(s), {} redundant file(s).",
        groups.len(),
        redundant
    ));
    for (index, group) in groups.iter().enumerate() {
        ctx.say(&format!(
            "\nGroup {} — {} file(s), {} ({} bytes)",
            index + 1,
            group.files.len(),
            human_size(group.size),
            group.size
        ));
        ctx.say(&format!("  hash: {}", group.hash));
        for (i, file) in group.files.iter().enumerate() {
            let role = if i == 0 { "keep" } else { "dupe" };
            ctx.say(&format!("  [{role}] {}", file.display()));
        }
    }
}

fn json_line(group: &DuplicateGroup) -> String {
    let files: Vec<String> = group
        .files
        .iter()
        .map(|path| format!("\"{}\"", escape_json(&path.display().to_string())))
        .collect();
    format!(
        "{{\"hash\":\"{}\",\"size\":{},\"files\":[{}]}}",
        escape_json(&group.hash),
        group.size,
        files.join(",")
    )
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if c < '\u{20}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Print a diagnostic message without polluting JSONL stdout.
fn report_message(ctx: &Context, msg: &str) {
    if ctx.json {
        if !ctx.quiet {
            eprintln!("{msg}");
        }
    } else {
        ctx.say(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("tbx-dedupe-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn test_ctx() -> Context {
        Context {
            dry_run: false,
            quiet: true,
            verbose: false,
            json: false,
            continue_on_error: false,
        }
    }

    fn build_args(paths: Vec<PathBuf>) -> DedupeArgs {
        DedupeArgs {
            min_size: 0,
            recursive: false,
            ext: vec![],
            move_to: None,
            delete: false,
            yes: false,
            apply: false,
            paths,
        }
    }

    #[test]
    fn parse_size_accepts_human_units() {
        assert_eq!(parse_size("100").unwrap(), 100);
        assert_eq!(parse_size("500K").unwrap(), 500 * 1024);
        assert_eq!(parse_size("500k").unwrap(), 500 * 1024);
        assert_eq!(parse_size("1M").unwrap(), 1024 * 1024);
        assert_eq!(parse_size("1m").unwrap(), 1024 * 1024);
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("2g").unwrap(), 2 * 1024 * 1024 * 1024);
        assert!(parse_size("").is_err());
        assert!(parse_size("abc").is_err());
        assert!(parse_size("1X").is_err());
    }

    #[test]
    fn same_content_same_hash() {
        let dir = tmpdir("determinism");
        let a = touch(&dir, "a.txt", b"same content");
        let b = touch(&dir, "b.txt", b"same content");
        let c = touch(&dir, "c.txt", b"different content");

        let ha = hash_file(&a).unwrap();
        let hb = hash_file(&b).unwrap();
        let hc = hash_file(&c).unwrap();
        assert_eq!(ha, hb);
        assert_ne!(ha, hc);
        assert_eq!(ha.len(), 64);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_one_group_of_two_identical_files() {
        let dir = tmpdir("basic");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");

        let files = vec![a.clone(), b.clone()];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
        assert_eq!(groups[0].size, 3);
        assert_eq!(groups[0].files, vec![a, b]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_duplicates_yields_empty_report() {
        let dir = tmpdir("nodup");
        let a = touch(&dir, "a.txt", b"one");
        let b = touch(&dir, "b.txt", b"two");

        let files = vec![a, b];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();

        assert!(groups.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn min_size_filters_small_files() {
        let dir = tmpdir("minsize");
        let small_a = touch(&dir, "small-a.txt", b"tiny");
        let small_b = touch(&dir, "small-b.txt", b"tiny");
        let large_content = vec![b'z'; 2048];
        let large_a = touch(&dir, "large-a.bin", &large_content);
        let large_b = touch(&dir, "large-b.bin", &large_content);

        let files = collect_files(std::slice::from_ref(&dir), false, &[], 1024).unwrap();
        assert!(files.contains(&large_a));
        assert!(files.contains(&large_b));
        assert!(!files.contains(&small_a));
        assert!(!files.contains(&small_b));

        let groups = find_duplicates(&files, &test_ctx()).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, vec![large_a, large_b]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ext_filter_is_case_insensitive_and_recursive_works() {
        let dir = tmpdir("ext");
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let a = touch(&sub, "A.TXT", b"same");
        let b = touch(&dir, "b.txt", b"same");

        let ext = ["TXT".to_string()];
        let files = collect_files(std::slice::from_ref(&dir), true, &ext, 0).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.contains(&a));
        assert!(files.contains(&b));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_to_moves_second_duplicate() {
        let dir = tmpdir("move");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");
        let target_dir = dir.join("dupes");

        let files = vec![a.clone(), b.clone()];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();
        let (moved, failed) = move_duplicates(&test_ctx(), &groups, &target_dir).unwrap();

        assert_eq!(moved, 1);
        assert_eq!(failed, 0);
        assert!(a.exists(), "first file must be kept");
        assert!(!b.exists(), "second file must be moved");
        assert!(target_dir.join("b.txt").exists());
        assert_eq!(fs::read(target_dir.join("b.txt")).unwrap(), b"dup");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_to_handles_name_collisions_with_suffix() {
        let dir = tmpdir("move-collision");
        let first = dir.join("first");
        let second = dir.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let a = touch(&first, "a.txt", b"dup");
        let b = touch(&second, "a.txt", b"dup");

        let files = vec![a.clone(), b.clone()];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();
        let target_dir = dir.join("target");
        let (moved, _) = move_duplicates(&test_ctx(), &groups, &target_dir).unwrap();

        assert_eq!(moved, 1);
        assert!(a.exists());
        assert!(!b.exists());
        assert!(target_dir.join("a.txt").exists());

        // A second move into the same dir must pick a suffixed name.
        let c = touch(&second, "a.txt", b"dup");
        let files = vec![a.clone(), c.clone()];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();
        let (moved, _) = move_duplicates(&test_ctx(), &groups, &target_dir).unwrap();

        assert_eq!(moved, 1);
        assert!(target_dir.join("a-1.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_with_apply_and_yes_removes_second_duplicate() {
        let dir = tmpdir("delete");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");

        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.delete = true;
        args.yes = true;
        args.apply = true;

        DedupeTool { args }.run(&test_ctx()).unwrap();

        assert!(a.exists(), "first file must be kept");
        assert!(!b.exists(), "second file must be deleted");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_preview_without_apply_or_yes_keeps_files() {
        let dir = tmpdir("delete-preview");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");

        // --delete without --apply (even with --yes)
        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.delete = true;
        args.yes = true;
        DedupeTool { args }.run(&test_ctx()).unwrap();
        assert!(a.exists());
        assert!(b.exists());

        // --delete without --yes (even with --apply)
        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.delete = true;
        args.apply = true;
        DedupeTool { args }.run(&test_ctx()).unwrap();
        assert!(a.exists());
        assert!(b.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_dry_run_overrides_apply_or_delete() {
        let dir = tmpdir("dryrun");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");

        let mut ctx = test_ctx();
        ctx.dry_run = true;

        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.delete = true;
        args.yes = true;
        args.apply = true;
        DedupeTool { args }.run(&ctx).unwrap();
        assert!(a.exists());
        assert!(b.exists());

        let target_dir = dir.join("dupes");
        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.move_to = Some(target_dir.clone());
        args.apply = true;
        DedupeTool { args }.run(&ctx).unwrap();
        assert!(!target_dir.exists());
        assert!(a.exists());
        assert!(b.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_output_is_valid_jsonl_and_parses_line_by_line() {
        let dir = tmpdir("json");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");
        let c = touch(&dir, "c.txt", b"other");
        let d = touch(&dir, "d.txt", b"other");

        let files = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        let groups = find_duplicates(&files, &test_ctx()).unwrap();
        assert_eq!(groups.len(), 2);

        let lines: Vec<String> = groups.iter().map(json_line).collect();
        for line in &lines {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                value["hash"].as_str().unwrap().len(),
                64,
                "hash should be a 64-char hex string"
            );
            assert!(value["size"].is_number());
            assert!(value["files"].is_array());
            assert!(value["files"].as_array().unwrap().len() >= 2);
        }

        // Windows forbids quotes and backslashes in file names, so exercise
        // JSON escaping with an in-memory path instead of a real file.
        let escaped = DuplicateGroup {
            hash: "0".repeat(64),
            size: 2,
            files: vec![
                PathBuf::from("a \"quoted\".txt"),
                PathBuf::from("back\\slash.txt"),
            ],
        };
        let value: serde_json::Value = serde_json::from_str(&json_line(&escaped)).unwrap();
        assert_eq!(value["files"][0], "a \"quoted\".txt");
        assert_eq!(value["files"][1], "back\\slash.txt");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_to_preview_without_apply_does_not_move() {
        let dir = tmpdir("move-preview");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");
        let target_dir = dir.join("dupes");

        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.move_to = Some(target_dir.clone());
        DedupeTool { args }.run(&test_ctx()).unwrap();

        assert!(!target_dir.exists());
        assert!(a.exists());
        assert!(b.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_to_with_apply_runs_through_tool() {
        let dir = tmpdir("move-apply");
        let a = touch(&dir, "a.txt", b"dup");
        let b = touch(&dir, "b.txt", b"dup");
        let target_dir = dir.join("dupes");

        let mut args = build_args(vec![a.clone(), b.clone()]);
        args.move_to = Some(target_dir.clone());
        args.apply = true;
        DedupeTool { args }.run(&test_ctx()).unwrap();

        assert!(a.exists());
        assert!(!b.exists());
        assert!(target_dir.join("b.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
