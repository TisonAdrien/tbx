use clap::Args;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use tbx_core::{json_error, json_ok, Context, Tool};
use walkdir::WalkDir;

#[derive(Args, Debug, Clone)]
pub struct RenameArgs {
    /// Regex pattern matched against the file stem (default: whole stem)
    #[arg(long, default_value = "^(.*)$")]
    pub regex: String,

    /// Replacement template. Uses $0 (full match), $1/$2/$name (capture groups),
    /// and {num} (numbering, requires --number).
    #[arg(long)]
    pub replace: String,

    /// Enable auto-numbering via {num} placeholder in --replace
    #[arg(long)]
    pub number: bool,

    /// Starting number for --number (default: 1)
    #[arg(long, default_value_t = 1)]
    pub number_start: u64,

    /// Increment for --number (default: 1)
    #[arg(long, default_value_t = 1)]
    pub number_step: u64,

    /// Zero-pad numbers to this width (default: 0 = no padding)
    #[arg(long, default_value_t = 0)]
    pub number_width: usize,

    /// Recurse into subdirectories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Only process files with these extensions (comma-separated, case-insensitive)
    #[arg(long, value_delimiter = ',')]
    pub ext: Vec<String>,

    /// Actually perform renames (without this: dry-run preview)
    #[arg(long)]
    pub apply: bool,

    /// Allow overwriting existing target files
    #[arg(long)]
    pub overwrite: bool,

    /// Match and replace the FULL filename (including extension).
    #[arg(long)]
    pub full: bool,

    /// Files or directories to process
    #[arg(required = true)]
    pub paths: Vec<PathBuf>,
}

pub struct RenameTool {
    pub args: RenameArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RenameStatus {
    Planned,
    Renamed,
    NoOp,
    Conflict,
    Error,
}

impl RenameStatus {
    fn as_str(&self) -> &'static str {
        match self {
            RenameStatus::Planned => "planned",
            RenameStatus::Renamed => "renamed",
            RenameStatus::NoOp => "noop",
            RenameStatus::Conflict => "conflict",
            RenameStatus::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RenameOp {
    pub(crate) source: PathBuf,
    pub(crate) target: PathBuf,
    pub(crate) status: RenameStatus,
    pub(crate) message: Option<String>,
}

impl Tool for RenameTool {
    fn name(&self) -> &'static str {
        "rename"
    }
    fn description(&self) -> &'static str {
        "Bulk rename files using regex, templates, and auto-numbering"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        let regex = Regex::new(&self.args.regex)
            .map_err(|e| anyhow::anyhow!("invalid --regex '{}': {e}", self.args.regex))?;

        if self.args.number && !self.args.replace.contains("{num}") {
            anyhow::bail!(
                "--number requires {{num}} in --replace template \
                 (e.g. --replace 'photo-{{num}}')"
            );
        }

        let files = collect_files(&self.args.paths, self.args.recursive, &self.args.ext)?;
        if files.is_empty() {
            if !ctx.json {
                ctx.say("No files matched.");
            }
            return Ok(());
        }

        let mut plan = build_plan(&files, &regex, &self.args);
        if plan.is_empty() {
            if !ctx.json {
                ctx.say("No files would be renamed.");
            }
            return Ok(());
        }

        validate_targets(&mut plan, self.args.overwrite);

        let should_apply = self.args.apply && !ctx.dry_run;

        if !should_apply {
            emit_report(ctx, &plan, true);
            return Ok(());
        }

        let conflicts = plan
            .iter()
            .filter(|op| op.status == RenameStatus::Conflict)
            .count();

        if conflicts > 0 && !ctx.continue_on_error_flag() {
            emit_report(ctx, &plan, true);
            anyhow::bail!(
                "aborted: {} conflict(s) detected; fix or use --continue-on-error",
                conflicts
            );
        }

        apply_two_phase(ctx, &mut plan);
        emit_report(ctx, &plan, false);

        Ok(())
    }
}

fn collect_files(
    paths: &[PathBuf],
    recursive: bool,
    ext_filter: &[String],
) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_file() {
            if matches_ext(path, ext_filter) {
                files.push(path.clone());
            }
        } else if path.is_dir() {
            if recursive {
                for entry in WalkDir::new(path).into_iter().filter_map(|e| e.ok()) {
                    if entry.file_type().is_file() {
                        let p = entry.path().to_path_buf();
                        if matches_ext(&p, ext_filter) {
                            files.push(p);
                        }
                    }
                }
            } else {
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    if entry.file_type()?.is_file() {
                        let p = entry.path();
                        if matches_ext(&p, ext_filter) {
                            files.push(p);
                        }
                    }
                }
            }
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn matches_ext(path: &Path, filter: &[String]) -> bool {
    if filter.is_empty() {
        return true;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => filter.iter().any(|f| f.eq_ignore_ascii_case(ext)),
        None => false,
    }
}

fn build_plan(files: &[PathBuf], regex: &Regex, args: &RenameArgs) -> Vec<RenameOp> {
    let mut plan = Vec::new();
    let mut number = args.number_start;

    for path in files {
        let (orig, ext) = split_name(path, args.full);

        if !regex.is_match(&orig) {
            continue;
        }

        let template = if args.number {
            let num_str = format_number(number, args.number_width);
            args.replace.replace("{num}", &num_str)
        } else {
            args.replace.clone()
        };

        let new_part = regex.replace_all(&orig, template.as_str()).into_owned();
        if args.number {
            number += args.number_step;
        }

        let new_name = reconstruct(&new_part, ext.as_deref(), args.full);
        let target = path.parent().unwrap_or(Path::new(".")).join(&new_name);

        let status = if target == *path {
            RenameStatus::NoOp
        } else {
            RenameStatus::Planned
        };

        plan.push(RenameOp {
            source: path.clone(),
            target,
            status,
            message: None,
        });
    }

    plan
}

fn split_name(path: &Path, full: bool) -> (String, Option<String>) {
    if full {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        (name, None)
    } else {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_string());
        (stem, ext)
    }
}

fn reconstruct(new_part: &str, ext: Option<&str>, full: bool) -> String {
    if full {
        new_part.to_string()
    } else {
        match ext {
            Some(e) => format!("{new_part}.{e}"),
            None => new_part.to_string(),
        }
    }
}

fn format_number(n: u64, width: usize) -> String {
    if width > 0 {
        format!("{:0width$}", n, width = width)
    } else {
        n.to_string()
    }
}

pub(crate) fn validate_targets(plan: &mut [RenameOp], overwrite: bool) {
    let mut by_target: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (i, op) in plan.iter().enumerate() {
        if op.status == RenameStatus::Planned {
            by_target.entry(op.target.clone()).or_default().push(i);
        }
    }
    for (target, indices) in &by_target {
        if indices.len() > 1 {
            for &i in indices {
                plan[i].status = RenameStatus::Conflict;
                plan[i].message = Some(format!(
                    "multiple files map to the same target: {}",
                    target.display()
                ));
            }
        }
    }

    let source_set: HashSet<PathBuf> = plan.iter().map(|op| op.source.clone()).collect();

    if !overwrite {
        for op in plan.iter_mut() {
            if op.status != RenameStatus::Planned {
                continue;
            }
            if op.target.exists() && !source_set.contains(&op.target) {
                op.status = RenameStatus::Conflict;
                op.message = Some(format!(
                    "target exists: {} (use --overwrite)",
                    op.target.display()
                ));
            }
        }
    }
}

pub(crate) fn apply_two_phase(ctx: &Context, plan: &mut [RenameOp]) {
    let active: Vec<usize> = plan
        .iter()
        .enumerate()
        .filter(|(_, op)| op.status == RenameStatus::Planned)
        .map(|(i, _)| i)
        .collect();

    if active.is_empty() {
        return;
    }

    let mut counter: u64 = 0;
    let mut temps: Vec<Option<PathBuf>> = vec![None; plan.len()];
    let mut phase1_errors = 0usize;

    for &i in &active {
        let temp = make_temp_path(&plan[i].source, &mut counter);
        match fs::rename(&plan[i].source, &temp) {
            Ok(_) => {
                ctx.detail(&format!(
                    "phase1: {} -> {}",
                    plan[i].source.display(),
                    temp.display()
                ));
                temps[i] = Some(temp);
            }
            Err(e) => {
                plan[i].status = RenameStatus::Error;
                plan[i].message = Some(format!("phase 1 failed: {e}"));
                phase1_errors += 1;
                if !ctx.continue_on_error_flag() {
                    break;
                }
            }
        }
    }

    if phase1_errors > 0 && !ctx.continue_on_error_flag() {
        for &i in &active {
            if let Some(temp) = temps[i].take() {
                let _ = fs::rename(&temp, &plan[i].source);
            }
        }
        return;
    }

    for &i in &active {
        if plan[i].status != RenameStatus::Planned {
            continue;
        }
        let temp = match temps[i].take() {
            Some(p) => p,
            None => continue,
        };
        match fs::rename(&temp, &plan[i].target) {
            Ok(_) => {
                plan[i].status = RenameStatus::Renamed;
                plan[i].message = None;
            }
            Err(e) => {
                plan[i].status = RenameStatus::Error;
                plan[i].message = Some(format!(
                    "phase 2 failed (file left at {}): {e}",
                    temp.display()
                ));
                if !ctx.continue_on_error_flag() {
                    break;
                }
            }
        }
    }
}

fn make_temp_path(source: &Path, counter: &mut u64) -> PathBuf {
    let dir = source.parent().unwrap_or(Path::new("."));
    let name = format!(".tbx-tmp-{}-{}", std::process::id(), *counter);
    *counter += 1;
    dir.join(name)
}

pub(crate) fn emit_report(ctx: &Context, plan: &[RenameOp], preview: bool) {
    for op in plan {
        if ctx.json {
            let msg = match &op.message {
                Some(m) => format!("\"{}\"", escape_json(m)),
                None => "null".to_string(),
            };
            let line = format!(
                "{{\"source\":\"{}\",\"target\":\"{}\",\"status\":\"{}\",\"message\":{}}}",
                escape_json(&op.source.display().to_string()),
                escape_json(&op.target.display().to_string()),
                op.status.as_str(),
                msg,
            );
            let value: serde_json::Value =
                serde_json::from_str(&line).expect("rename JSON line must be valid");
            if matches!(op.status, RenameStatus::Conflict | RenameStatus::Error) {
                json_error(
                    &value,
                    op.message.as_deref().unwrap_or_else(|| op.status.as_str()),
                );
            } else {
                json_ok(&value);
            }
        } else {
            let line = match op.status {
                RenameStatus::Planned => {
                    format!("  {} -> {}", op.source.display(), op.target.display())
                }
                RenameStatus::Renamed => {
                    format!("  OK {} -> {}", op.source.display(), op.target.display())
                }
                RenameStatus::NoOp => format!("  = {} (no-op)", op.source.display()),
                RenameStatus::Conflict => format!(
                    "  !! {} -> {} [{}]",
                    op.source.display(),
                    op.target.display(),
                    op.message.as_deref().unwrap_or("conflict")
                ),
                RenameStatus::Error => format!(
                    "  ERR {} -> {} [{}]",
                    op.source.display(),
                    op.target.display(),
                    op.message.as_deref().unwrap_or("error")
                ),
            };
            println!("{line}");
        }
    }

    if !ctx.json {
        let renamed = plan
            .iter()
            .filter(|o| o.status == RenameStatus::Renamed)
            .count();
        let planned = plan
            .iter()
            .filter(|o| o.status == RenameStatus::Planned)
            .count();
        let conflicts = plan
            .iter()
            .filter(|o| o.status == RenameStatus::Conflict)
            .count();
        let errors = plan
            .iter()
            .filter(|o| o.status == RenameStatus::Error)
            .count();

        if preview {
            println!();
            if conflicts > 0 || errors > 0 {
                println!(
                    "DRY-RUN: {planned} would be renamed, {conflicts} conflict(s), {errors} error(s)."
                );
            } else {
                println!("DRY-RUN: {planned} file(s) would be renamed. Use --apply to execute.");
            }
        } else {
            println!();
            println!("Renamed {renamed} file(s), {errors} error(s).");
        }
    }
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("tbx-rename-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, b"x").unwrap();
        p
    }

    fn build_args(regex: &str, replace: &str) -> RenameArgs {
        RenameArgs {
            regex: regex.to_string(),
            replace: replace.to_string(),
            number: false,
            number_start: 1,
            number_step: 1,
            number_width: 0,
            recursive: false,
            ext: vec![],
            apply: false,
            overwrite: false,
            full: false,
            paths: vec![],
        }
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

    #[test]
    fn basic_rename_from_regex_capture() {
        let dir = tmpdir("basic");
        let f = touch(&dir, "IMG_001.jpg");

        let args = build_args(r"IMG_(\d+)", "photo-$1");
        let regex = Regex::new(&args.regex).unwrap();
        let plan = build_plan(std::slice::from_ref(&f), &regex, &args);

        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].status, RenameStatus::Planned);
        assert_eq!(plan[0].target, dir.join("photo-001.jpg"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbering_with_placeholder() {
        let dir = tmpdir("numbering");
        let files: Vec<PathBuf> = (1..=3)
            .map(|i| touch(&dir, &format!("file_{i}.txt")))
            .collect();

        let mut args = build_args(r"^(.*)$", "photo-{num}");
        args.number = true;
        args.number_width = 2;

        let regex = Regex::new(&args.regex).unwrap();
        let plan = build_plan(&files, &regex, &args);

        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].target, dir.join("photo-01.txt"));
        assert_eq!(plan[1].target, dir.join("photo-02.txt"));
        assert_eq!(plan[2].target, dir.join("photo-03.txt"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_op_when_target_equals_source() {
        let dir = tmpdir("noop");
        let f = touch(&dir, "same.txt");

        let args = build_args(r"^(.*)$", "$0");
        let regex = Regex::new(&args.regex).unwrap();
        let plan = build_plan(&[f], &regex, &args);

        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].status, RenameStatus::NoOp);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflict_when_target_exists() {
        let dir = tmpdir("conflict");
        let _a = touch(&dir, "a.txt");
        let b = touch(&dir, "b.txt");

        let args = build_args(r"^(.*)$", "a");
        let regex = Regex::new(&args.regex).unwrap();
        let mut plan = build_plan(&[b], &regex, &args);
        validate_targets(&mut plan, false);

        assert_eq!(plan[0].status, RenameStatus::Conflict);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_simple_rename() {
        let dir = tmpdir("apply");
        let f = touch(&dir, "foo.txt");

        let args = build_args(r"^foo$", "bar");
        let regex = Regex::new(&args.regex).unwrap();
        let mut plan = build_plan(std::slice::from_ref(&f), &regex, &args);
        validate_targets(&mut plan, false);

        apply_two_phase(&test_ctx(), &mut plan);

        assert_eq!(plan[0].status, RenameStatus::Renamed);
        assert!(!f.exists(), "source should no longer exist");
        assert!(dir.join("bar.txt").exists(), "target should exist");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_mode_changes_extension() {
        let dir = tmpdir("full");
        let f = touch(&dir, "photo.png");

        let mut args = build_args(r"\.png$", ".jpg");
        args.full = true;
        let regex = Regex::new(&args.regex).unwrap();
        let plan = build_plan(&[f], &regex, &args);

        assert_eq!(plan[0].target, dir.join("photo.jpg"));

        let _ = fs::remove_dir_all(&dir);
    }
}
