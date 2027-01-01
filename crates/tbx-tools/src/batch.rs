//! `tbx batch` — run tbx commands from a JSONL manifest with retries, timeouts,
//! and a resumable checkpoint.
//!
//! Batch never invokes a shell. Jobs only become the selected tbx binary plus
//! an argv array, so metacharacters in arguments are passed through literally.
//! Without `--apply` the manifest is validated and printed as a plan; nothing is
//! executed and no checkpoint is written.

use crate::util;
use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand};
use rayon::prelude::*;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use tbx_core::json::emit_json;
use tbx_core::{Context as TbxContext, Tool};

const CHECKPOINT_VERSION: u32 = 1;
const MAX_RETRIES: u32 = 1000;
/// Maximum number of bytes kept from each child output stream.
const CAPTURE_LIMIT: usize = 64 * 1024;
const MANIFEST_FIELDS: &[&str] = &[
    "id", "args", "command", "tool", "file", "options", "cwd", "retries", "timeout",
];

// ---------------------------------------------------------------------------
// Command-line interface
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug)]
pub enum BatchCmd {
    /// Run the jobs in a JSONL manifest
    #[command(
        long_about = "Run the jobs in a JSONL manifest.\n\n\
        Each non-empty line is a JSON object describing one tbx invocation. \
        Three shapes are accepted:\n  \
        {\"id\":\"a\",\"args\":[\"hash\",\"--json\",\"file.txt\"],\"retries\":1,\"timeout\":60}\n  \
        {\"id\":\"b\",\"command\":[\"tbx\",\"hash\",\"file.txt\"]}\n  \
        {\"id\":\"c\",\"tool\":\"hash\",\"file\":\"file.txt\",\"options\":[\"-r\"]}\n\n\
        `command` may also be a single bare subcommand name, which is combined \
        with `args`. Shell strings such as \"hash file.txt\" are rejected. A \
        leading \"tbx\" in the argv is stripped. Optional keys: `cwd`, \
        `retries` (default 0), and `timeout` (seconds, 0 or omitted = none). \
        Arguments beyond the subcommand are passed through to the child \
        literally; batch itself never uses a shell.\n\n\
        Without --apply the manifest is validated and the plan is printed; no \
        job runs and no checkpoint is written. With --apply each job is executed \
        as `tbx <argv...>`, up to --jobs at a time. The checkpoint is written \
        atomically after every attempt, so a crashed run can be continued with \
        --resume; jobs whose checkpoint entry succeeded are skipped.\n\n\
        A job's identity is the BLAKE3 hash of its id, argv, cwd, optional input \
        file contents, and effective timeout. Retry counts do not affect the \
        hash. If a job fails, its entry records the exit code and error; with \
        --resume it is tried again. stdout and stderr are captured up to 64 KiB \
        each per attempt.\n\n\
        Examples:\n  \
        tbx batch run jobs.jsonl                         # preview the plan\n  \
        tbx batch run jobs.jsonl --jobs 4 --apply\n  \
        tbx batch run jobs.jsonl --resume --jobs 4 --apply\n  \
        tbx batch run jobs.jsonl --overwrite --apply\n  \
        tbx batch run jobs.jsonl --apply --tbx-bin ./target/debug/tbx",
        after_help = "Exit status is non-zero if any job fails or a checkpoint cannot be saved."
    )]
    Run(BatchRunArgs),
    /// Show the state of a batch checkpoint
    #[command(long_about = "Show the state of a batch checkpoint.\n\n\
        Prints the number of recorded jobs, their status counts, and one line \
        per job. Jobs that have never been started are not present in the \
        checkpoint, so `pending` only counts explicitly queued entries.\n\n\
        Examples:\n  \
        tbx batch status .tbx/batch.state\n  \
        tbx --json batch status .tbx/batch.state")]
    Status(BatchStatusArgs),
}

#[derive(Args, Debug, Clone)]
pub struct BatchRunArgs {
    /// JSONL manifest with one job object per line
    pub manifest: PathBuf,
    /// Number of jobs to execute in parallel
    #[arg(long, default_value_t = 1, value_name = "N")]
    pub jobs: usize,
    /// Checkpoint state file
    #[arg(long, default_value = ".tbx/batch.state", value_name = "FILE")]
    pub checkpoint: PathBuf,
    /// Continue a checkpoint, skipping jobs already marked succeeded
    #[arg(long, conflicts_with = "overwrite")]
    pub resume: bool,
    /// Replace an existing checkpoint and start from scratch
    #[arg(long)]
    pub overwrite: bool,
    /// Retry override for every job (default: the job's own retries)
    #[arg(long, value_name = "N")]
    pub retries: Option<u32>,
    /// Per-attempt timeout override in seconds (0 = no timeout)
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,
    /// tbx binary or command name used to run jobs
    #[arg(long, value_name = "PATH")]
    pub tbx_bin: Option<PathBuf>,
    /// Execute the jobs (without this flag only the plan is shown)
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args, Debug, Clone)]
pub struct BatchStatusArgs {
    /// Checkpoint file written by `tbx batch run`
    pub checkpoint: PathBuf,
}

pub struct BatchTool {
    pub cmd: BatchCmd,
}

impl Tool for BatchTool {
    fn name(&self) -> &'static str {
        "batch"
    }

    fn description(&self) -> &'static str {
        "Run tbx commands from a JSONL manifest with retries, timeouts, and checkpoints."
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        match &self.cmd {
            BatchCmd::Run(args) => run_command(args, ctx),
            BatchCmd::Status(args) => status_command(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Manifest parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct JobSpec {
    index: usize,
    id: String,
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    retries: u32,
    timeout: Option<u64>,
    hash: String,
}

fn line_error(path: &Path, line: usize, message: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{} line {line}: {message}", path.display())
}

fn parse_manifest(
    path: &Path,
    cwd_base: &Path,
    retries_override: Option<u32>,
    timeout_override: Option<u64>,
) -> Result<Vec<JobSpec>> {
    if let Some(retries) = retries_override {
        if retries > MAX_RETRIES {
            bail!("--retries {retries} is too large (maximum {MAX_RETRIES})");
        }
    }
    let text =
        fs::read_to_string(path).with_context(|| format!("read manifest {}", path.display()))?;
    let text = util::strip_bom(&text);
    let mut jobs: Vec<JobSpec> = Vec::new();
    let mut ids: HashSet<String> = HashSet::new();
    let mut hashes: HashSet<String> = HashSet::new();

    for (line_index, raw_line) in text.lines().enumerate() {
        let line_number = line_index + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .with_context(|| format!("{} line {line_number}: invalid JSON", path.display()))?;
        let object = value
            .as_object()
            .ok_or_else(|| line_error(path, line_number, "each line must be a JSON object"))?;
        if let Some(key) = object
            .keys()
            .find(|key| !MANIFEST_FIELDS.contains(&key.as_str()))
        {
            bail!(
                "{} line {line_number}: unknown field \"{key}\" (allowed: {})",
                path.display(),
                MANIFEST_FIELDS.join(", ")
            );
        }

        let record_index = jobs.len() + 1;
        let explicit_id = match object.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                if text.is_empty() {
                    bail!(
                        "{} line {line_number}: \"id\" must not be empty",
                        path.display()
                    );
                }
                if text.chars().any(|ch| ch.is_control()) {
                    bail!(
                        "{} line {line_number}: \"id\" must not contain control characters",
                        path.display()
                    );
                }
                Some(text.clone())
            }
            Some(_) => bail!(
                "{} line {line_number}: \"id\" must be a string",
                path.display()
            ),
        };

        let argv = build_job_argv(object, path, line_number)?;

        let cwd = match object.get("cwd") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                if text.is_empty() {
                    bail!(
                        "{} line {line_number}: \"cwd\" must not be empty",
                        path.display()
                    );
                }
                let candidate = PathBuf::from(text);
                let resolved = if candidate.is_absolute() {
                    candidate
                } else {
                    cwd_base.join(candidate)
                };
                let canonical = fs::canonicalize(&resolved).with_context(|| {
                    format!(
                        "{} line {line_number}: resolve cwd {}",
                        path.display(),
                        resolved.display()
                    )
                })?;
                if !canonical.is_dir() {
                    bail!(
                        "{} line {line_number}: cwd {} is not a directory",
                        path.display(),
                        canonical.display()
                    );
                }
                Some(canonical)
            }
            Some(_) => bail!(
                "{} line {line_number}: \"cwd\" must be a string",
                path.display()
            ),
        };

        let job_retries =
            parse_optional_u32(object.get("retries"), path, line_number, "retries")?.unwrap_or(0);
        if job_retries > MAX_RETRIES {
            bail!(
                "{} line {line_number}: retries {job_retries} is too large (maximum {MAX_RETRIES})",
                path.display()
            );
        }
        let retries = retries_override.unwrap_or(job_retries);
        let job_timeout = parse_optional_timeout(object.get("timeout"), path, line_number)?;
        let timeout = match timeout_override {
            Some(0) => None,
            Some(seconds) => Some(seconds),
            None => job_timeout,
        };

        let file_hash = match object.get("file") {
            Some(Value::String(file)) => {
                let file_path = Path::new(file);
                let resolved = if file_path.is_absolute() {
                    file_path.to_path_buf()
                } else {
                    cwd.clone()
                        .unwrap_or_else(|| cwd_base.to_path_buf())
                        .join(file_path)
                };
                file_content_hash(&resolved).with_context(|| {
                    format!(
                        "{} line {line_number}: hash input file {}",
                        path.display(),
                        resolved.display()
                    )
                })?
            }
            _ => None,
        };

        let id = match explicit_id {
            Some(id) => {
                if ids.contains(&id) {
                    bail!(
                        "{} line {line_number}: duplicate job id \"{id}\"",
                        path.display()
                    );
                }
                id
            }
            None => {
                let mut suffix = 1usize;
                loop {
                    let candidate = if suffix == 1 {
                        format!("job-{record_index}")
                    } else {
                        format!("job-{record_index}-{suffix}")
                    };
                    if !ids.contains(&candidate) {
                        break candidate;
                    }
                    suffix += 1;
                }
            }
        };

        let hash = canonical_job_hash(&id, &argv, cwd.as_deref(), file_hash.as_deref(), timeout);
        if !hashes.insert(hash.clone()) {
            bail!(
                "{} line {line_number}: job \"{id}\" has the same identity as an earlier job",
                path.display()
            );
        }
        if !ids.insert(id.clone()) {
            bail!(
                "{} line {line_number}: duplicate job id \"{id}\"",
                path.display()
            );
        }

        jobs.push(JobSpec {
            index: jobs.len(),
            id,
            argv,
            cwd,
            retries,
            timeout,
            hash,
        });
    }

    if jobs.is_empty() {
        bail!("manifest {} contains no jobs", path.display());
    }
    Ok(jobs)
}

fn parse_optional_u32(
    value: Option<&Value>,
    path: &Path,
    line: usize,
    field: &str,
) -> Result<Option<u32>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                line_error(
                    path,
                    line,
                    format!("\"{field}\" must be a non-negative integer"),
                )
            })?;
            let number = u32::try_from(number).map_err(|_| {
                line_error(
                    path,
                    line,
                    format!("\"{field}\" is too large (maximum {})", u32::MAX),
                )
            })?;
            Ok(Some(number))
        }
    }
}

fn parse_optional_timeout(value: Option<&Value>, path: &Path, line: usize) -> Result<Option<u64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let seconds = value.as_u64().ok_or_else(|| {
                line_error(
                    path,
                    line,
                    "\"timeout\" must be a non-negative integer number of seconds",
                )
            })?;
            Ok(if seconds == 0 { None } else { Some(seconds) })
        }
    }
}

fn optional_string_array(
    value: Option<&Value>,
    path: &Path,
    line: usize,
    field: &str,
) -> Result<Vec<String>> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut strings = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or_else(|| {
                    line_error(
                        path,
                        line,
                        format!("\"{field}\" must be an array of strings"),
                    )
                })?;
                strings.push(text.to_string());
            }
            Ok(strings)
        }
        Some(_) => bail!(
            "{} line {line}: \"{field}\" must be an array of strings",
            path.display()
        ),
    }
}

fn parse_command_string(text: &str, path: &Path, line: usize) -> Result<Vec<String>> {
    if text.is_empty() {
        bail!(
            "{} line {line}: \"command\" must not be empty",
            path.display()
        );
    }
    if !is_subcommand_token(text) {
        bail!(
            "{} line {line}: \"command\" must be a single tbx subcommand name or an argv array; shell strings are not supported",
            path.display()
        );
    }
    Ok(vec![text.to_string()])
}

fn is_subcommand_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn validate_subcommand_token(token: &str, path: &Path, line: usize) -> Result<()> {
    if token.is_empty() {
        bail!(
            "{} line {line}: the tbx subcommand must not be empty",
            path.display()
        );
    }
    if !is_subcommand_token(token) {
        bail!(
            "{} line {line}: invalid tbx subcommand \"{token}\" (expected a bare subcommand name such as \"hash\", not a path or shell string)",
            path.display()
        );
    }
    Ok(())
}

fn finalize_argv(mut argv: Vec<String>, path: &Path, line: usize) -> Result<Vec<String>> {
    if argv
        .first()
        .map(|first| first == "tbx" || first == "tbx.exe")
        .unwrap_or(false)
    {
        argv.remove(0);
    }
    if argv.is_empty() {
        bail!(
            "{} line {line}: the job has no tbx subcommand",
            path.display()
        );
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        bail!(
            "{} line {line}: job arguments must not contain NUL characters",
            path.display()
        );
    }
    validate_subcommand_token(&argv[0], path, line)?;
    Ok(argv)
}

fn build_job_argv(object: &Map<String, Value>, path: &Path, line: usize) -> Result<Vec<String>> {
    let has_args = object.get("args").is_some_and(|value| !value.is_null());
    let has_options = object.get("options").is_some_and(|value| !value.is_null());
    let args = optional_string_array(object.get("args"), path, line, "args")?;
    let options = optional_string_array(object.get("options"), path, line, "options")?;
    let command = match object.get("command") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(parse_command_string(text, path, line)?),
        Some(Value::Array(_)) => Some(optional_string_array(
            object.get("command"),
            path,
            line,
            "command",
        )?),
        Some(_) => bail!(
            "{} line {line}: \"command\" must be a string or an array of strings",
            path.display()
        ),
    };
    let tool = match object.get("tool") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            validate_subcommand_token(text, path, line)?;
            Some(text.clone())
        }
        Some(_) => bail!("{} line {line}: \"tool\" must be a string", path.display()),
    };
    let file = match object.get("file") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            if text.is_empty() {
                bail!("{} line {line}: \"file\" must not be empty", path.display());
            }
            if text.contains('\0') {
                bail!(
                    "{} line {line}: \"file\" must not contain NUL characters",
                    path.display()
                );
            }
            Some(text.clone())
        }
        Some(_) => bail!("{} line {line}: \"file\" must be a string", path.display()),
    };

    if let Some(tool) = tool {
        if command.is_some() || has_args {
            bail!(
                "{} line {line}: use either \"tool\"/\"file\"/\"options\" or \"command\"/\"args\", not both",
                path.display()
            );
        }
        let mut argv = vec![tool];
        if let Some(file) = file {
            argv.push(file);
        }
        argv.extend(options);
        finalize_argv(argv, path, line)
    } else {
        if file.is_some() {
            bail!(
                "{} line {line}: \"file\" requires \"tool\" (or put the path in \"args\")",
                path.display()
            );
        }
        if has_options {
            bail!(
                "{} line {line}: \"options\" requires \"tool\" (or put the flags in \"args\")",
                path.display()
            );
        }
        let mut argv = command.unwrap_or_default();
        argv.extend(args);
        if argv.is_empty() {
            bail!(
                "{} line {line}: the job has no arguments; use \"args\", \"command\", or \"tool\"",
                path.display()
            );
        }
        finalize_argv(argv, path, line)
    }
}

fn file_content_hash(path: &Path) -> Result<Option<String>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect input file {}", path.display()))
        }
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let file =
        fs::File::open(path).with_context(|| format!("open input file {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("read input file {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

/// Identity of a job for checkpointing and resume.
///
/// The id keeps logically different jobs with identical argv apart, the cwd
/// keeps the same command in different directories apart, the file content
/// hash invalidates a job when its declared input changes, and the timeout is
/// part of the effective behaviour. Retries are deliberately excluded so
/// rerunning with a different retry count still finds the same checkpoint
/// entries.
fn canonical_job_hash(
    id: &str,
    argv: &[String],
    cwd: Option<&Path>,
    file_hash: Option<&str>,
    timeout: Option<u64>,
) -> String {
    let cwd_text = cwd.map(|path| path.to_string_lossy().to_string());
    let value = json!([1u32, id, argv, cwd_text, file_hash, timeout]);
    let serialized = value.to_string();
    blake3::hash(serialized.as_bytes()).to_hex().to_string()
}

// ---------------------------------------------------------------------------
// Checkpoint
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobStatus {
    Running,
    Succeeded,
    Failed,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Succeeded => "succeeded",
            JobStatus::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "running" => Some(JobStatus::Running),
            "succeeded" => Some(JobStatus::Succeeded),
            "failed" => Some(JobStatus::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct CheckpointEntry {
    id: String,
    status: JobStatus,
    exit_code: Option<i32>,
    attempts: u32,
    started_at: Option<String>,
    finished_at: Option<String>,
    duration_ms: Option<u64>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct Checkpoint {
    version: u32,
    jobs: BTreeMap<String, CheckpointEntry>,
}

impl Checkpoint {
    fn new() -> Self {
        Self {
            version: CHECKPOINT_VERSION,
            jobs: BTreeMap::new(),
        }
    }
}

fn checkpoint_to_value(checkpoint: &Checkpoint) -> Value {
    let mut jobs = Map::new();
    for (hash, entry) in &checkpoint.jobs {
        jobs.insert(
            hash.clone(),
            json!({
                "id": &entry.id,
                "status": entry.status.as_str(),
                "exit_code": entry.exit_code,
                "attempts": entry.attempts,
                "started_at": &entry.started_at,
                "finished_at": &entry.finished_at,
                "duration_ms": entry.duration_ms,
                "error": &entry.error,
            }),
        );
    }
    json!({
        "version": checkpoint.version,
        "jobs": jobs,
    })
}

fn optional_json_string(
    object: &Map<String, Value>,
    field: &str,
    path: &Path,
    hash: &str,
) -> Result<Option<String>> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => bail!(
            "checkpoint {} job {hash}: \"{field}\" must be a string or null",
            path.display()
        ),
    }
}

fn parse_checkpoint_value(value: &Value, path: &Path) -> Result<Checkpoint> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow!("checkpoint {} must be a JSON object", path.display()))?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            anyhow!(
                "checkpoint {} is missing a numeric \"version\"",
                path.display()
            )
        })?;
    if version != u64::from(CHECKPOINT_VERSION) {
        bail!(
            "checkpoint {} has unsupported version {version} (expected {CHECKPOINT_VERSION})",
            path.display()
        );
    }
    let jobs_value = object
        .get("jobs")
        .ok_or_else(|| anyhow!("checkpoint {} is missing \"jobs\"", path.display()))?;
    let jobs_object = jobs_value.as_object().ok_or_else(|| {
        anyhow!(
            "checkpoint {} field \"jobs\" must be an object",
            path.display()
        )
    })?;
    let mut jobs = BTreeMap::new();
    for (hash, entry_value) in jobs_object {
        let entry = entry_value
            .as_object()
            .ok_or_else(|| anyhow!("checkpoint {} job {hash} must be an object", path.display()))?;
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow!(
                    "checkpoint {} job {hash} is missing a string \"id\"",
                    path.display()
                )
            })?
            .to_string();
        let status_text = entry.get("status").and_then(Value::as_str).ok_or_else(|| {
            anyhow!(
                "checkpoint {} job {hash} is missing a string \"status\"",
                path.display()
            )
        })?;
        let status = JobStatus::parse(status_text).ok_or_else(|| {
            anyhow!(
                "checkpoint {} job {hash} has unknown status \"{status_text}\"",
                path.display()
            )
        })?;
        let exit_code = match entry.get("exit_code") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let number = value.as_i64().ok_or_else(|| {
                    anyhow!(
                        "checkpoint {} job {hash}: \"exit_code\" must be an integer or null",
                        path.display()
                    )
                })?;
                Some(i32::try_from(number).map_err(|_| {
                    anyhow!(
                        "checkpoint {} job {hash}: \"exit_code\" {number} is out of range",
                        path.display()
                    )
                })?)
            }
        };
        let attempts = match entry.get("attempts") {
            None | Some(Value::Null) => 0,
            Some(value) => {
                let number = value.as_u64().ok_or_else(|| {
                    anyhow!(
                        "checkpoint {} job {hash}: \"attempts\" must be a non-negative integer",
                        path.display()
                    )
                })?;
                u32::try_from(number).map_err(|_| {
                    anyhow!(
                        "checkpoint {} job {hash}: \"attempts\" {number} is out of range",
                        path.display()
                    )
                })?
            }
        };
        let duration_ms = match entry.get("duration_ms") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                anyhow!(
                    "checkpoint {} job {hash}: \"duration_ms\" must be a non-negative integer or null",
                    path.display()
                )
            })?),
        };
        jobs.insert(
            hash.clone(),
            CheckpointEntry {
                id,
                status,
                exit_code,
                attempts,
                started_at: optional_json_string(entry, "started_at", path, hash)?,
                finished_at: optional_json_string(entry, "finished_at", path, hash)?,
                duration_ms,
                error: optional_json_string(entry, "error", path, hash)?,
            },
        );
    }
    Ok(Checkpoint {
        version: CHECKPOINT_VERSION,
        jobs,
    })
}

fn load_checkpoint(path: &Path) -> Result<Option<Checkpoint>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("read checkpoint {}", path.display()))
        }
    };
    let value: Value = serde_json::from_str(util::strip_bom(&text))
        .with_context(|| format!("parse checkpoint {}", path.display()))?;
    parse_checkpoint_value(&value, path).map(Some)
}

fn save_checkpoint(path: &Path, checkpoint: &Checkpoint) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(&checkpoint_to_value(checkpoint))
        .context("serialize checkpoint")?;
    bytes.push(b'\n');
    util::write_atomic(path, &bytes).with_context(|| format!("write checkpoint {}", path.display()))
}

// ---------------------------------------------------------------------------
// Running jobs
// ---------------------------------------------------------------------------

struct Shared {
    checkpoint_path: PathBuf,
    checkpoint: Mutex<Checkpoint>,
    errors: Mutex<Vec<String>>,
}

impl Shared {
    fn update_checkpoint(&self, change: impl FnOnce(&mut Checkpoint)) {
        let mut guard = self
            .checkpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        change(&mut guard);
        let result = save_checkpoint(&self.checkpoint_path, &guard);
        drop(guard);
        if let Err(error) = result {
            self.push_error(format!(
                "could not save checkpoint {}: {error:#}",
                self.checkpoint_path.display()
            ));
        }
    }

    fn push_error(&self, message: String) {
        let mut errors = self
            .errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !errors.iter().any(|existing| existing == &message) {
            errors.push(message);
        }
    }

    fn errors(&self) -> Vec<String> {
        self.errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn entry(&self, hash: &str) -> Option<CheckpointEntry> {
        self.checkpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .jobs
            .get(hash)
            .cloned()
    }
}

fn set_checkpoint_entry(shared: &Shared, job: &JobSpec, entry: CheckpointEntry) {
    shared.update_checkpoint(|checkpoint| {
        checkpoint.jobs.insert(job.hash.clone(), entry);
    });
}

fn now_string() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[derive(Debug, Clone)]
struct AttemptOutcome {
    success: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    error: Option<String>,
    duration: Duration,
}

fn spawn_capture<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<(String, bool)> {
    thread::spawn(move || {
        let mut captured: Vec<u8> = Vec::with_capacity(4096);
        let mut buffer = [0u8; 8192];
        let mut truncated = false;
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if captured.len() < CAPTURE_LIMIT {
                        let room = CAPTURE_LIMIT - captured.len();
                        let take = room.min(read);
                        captured.extend_from_slice(&buffer[..take]);
                        if take < read {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        (String::from_utf8_lossy(&captured).into_owned(), truncated)
    })
}

/// Run one attempt of a job with its own timeout. The child is killed and
/// reaped when the timeout expires, and both output pipes are drained by
/// reader threads so the child can never block on a full pipe.
fn run_attempt(binary: &Path, job: &JobSpec, timeout: Option<u64>) -> AttemptOutcome {
    let started = Instant::now();
    let mut command = Command::new(binary);
    command.args(&job.argv);
    if let Some(cwd) = &job.cwd {
        command.current_dir(cwd);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return AttemptOutcome {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                error: Some(format!("failed to start {}: {error}", binary.display())),
                duration: started.elapsed(),
            };
        }
    };

    let stdout_reader = child.stdout.take().map(spawn_capture);
    let stderr_reader = child.stderr.take().map(spawn_capture);
    let timeout_duration = timeout
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs);
    let mut timed_out = false;
    let mut wait_error: Option<String> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if let Some(limit) = timeout_duration {
                    if started.elapsed() >= limit {
                        timed_out = true;
                        let _ = child.kill();
                        if let Err(error) = child.wait() {
                            wait_error = Some(format!("wait after timeout: {error}"));
                        }
                        break None;
                    }
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                wait_error = Some(format!("wait for process: {error}"));
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let (stdout, stdout_truncated) = match stdout_reader {
        Some(handle) => handle.join().unwrap_or_else(|_| (String::new(), false)),
        None => (String::new(), false),
    };
    let (stderr, stderr_truncated) = match stderr_reader {
        Some(handle) => handle.join().unwrap_or_else(|_| (String::new(), false)),
        None => (String::new(), false),
    };
    let duration = started.elapsed();

    if timed_out {
        return AttemptOutcome {
            success: false,
            exit_code: None,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            error: Some(format!(
                "timed out after {} second(s)",
                timeout.unwrap_or(0)
            )),
            duration,
        };
    }
    if let Some(error) = wait_error {
        return AttemptOutcome {
            success: false,
            exit_code: None,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            error: Some(error),
            duration,
        };
    }
    match status {
        Some(status) => {
            let success = status.success();
            AttemptOutcome {
                success,
                exit_code: status.code(),
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
                error: if success {
                    None
                } else {
                    Some(format!("command failed with {status}"))
                },
                duration,
            }
        }
        None => AttemptOutcome {
            success: false,
            exit_code: None,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            error: Some("process exited without a status".to_string()),
            duration,
        },
    }
}

#[derive(Debug, Clone)]
struct JobResult {
    index: usize,
    id: String,
    hash: String,
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    retries: u32,
    timeout: Option<u64>,
    status: &'static str,
    exit_code: Option<i32>,
    attempts: u32,
    duration_ms: u64,
    started_at: Option<String>,
    finished_at: Option<String>,
    stdout: Option<String>,
    stderr: Option<String>,
    stdout_truncated: bool,
    stderr_truncated: bool,
    error: Option<String>,
}

fn planned_result(
    job: &JobSpec,
    status: &'static str,
    previous: Option<&CheckpointEntry>,
) -> JobResult {
    JobResult {
        index: job.index,
        id: job.id.clone(),
        hash: job.hash.clone(),
        argv: job.argv.clone(),
        cwd: job.cwd.clone(),
        retries: job.retries,
        timeout: job.timeout,
        status,
        exit_code: previous.and_then(|entry| entry.exit_code),
        attempts: previous.map(|entry| entry.attempts).unwrap_or(0),
        duration_ms: previous.and_then(|entry| entry.duration_ms).unwrap_or(0),
        started_at: previous.and_then(|entry| entry.started_at.clone()),
        finished_at: previous.and_then(|entry| entry.finished_at.clone()),
        stdout: None,
        stderr: None,
        stdout_truncated: false,
        stderr_truncated: false,
        error: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_job_result(
    job: &JobSpec,
    status: &'static str,
    exit_code: Option<i32>,
    attempts: u32,
    started_at: Option<String>,
    finished_at: Option<String>,
    duration_ms: u64,
    outcome: Option<AttemptOutcome>,
) -> JobResult {
    let (stdout, stderr, stdout_truncated, stderr_truncated, error) = match outcome {
        Some(outcome) => (
            Some(outcome.stdout),
            Some(outcome.stderr),
            outcome.stdout_truncated,
            outcome.stderr_truncated,
            outcome.error,
        ),
        None => (None, None, false, false, None),
    };
    JobResult {
        index: job.index,
        id: job.id.clone(),
        hash: job.hash.clone(),
        argv: job.argv.clone(),
        cwd: job.cwd.clone(),
        retries: job.retries,
        timeout: job.timeout,
        status,
        exit_code,
        attempts,
        duration_ms,
        started_at,
        finished_at,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        error,
    }
}

fn execute_job(job: &JobSpec, binary: &Path, shared: &Shared) -> JobResult {
    let previous = shared.entry(&job.hash);
    let base_attempts = previous.as_ref().map(|entry| entry.attempts).unwrap_or(0);
    let started_at = previous
        .as_ref()
        .and_then(|entry| entry.started_at.clone())
        .unwrap_or_else(now_string);
    let mut cumulative_duration = previous
        .as_ref()
        .and_then(|entry| entry.duration_ms)
        .unwrap_or(0);
    let attempts_this_run = job.retries.saturating_add(1);
    let mut final_attempts = base_attempts;
    let mut last_exit_code = None;
    let mut last_outcome: Option<AttemptOutcome> = None;

    for attempt in 1..=attempts_this_run {
        let planned_attempts = base_attempts.saturating_add(attempt);
        final_attempts = planned_attempts;
        set_checkpoint_entry(
            shared,
            job,
            CheckpointEntry {
                id: job.id.clone(),
                status: JobStatus::Running,
                exit_code: None,
                attempts: planned_attempts,
                started_at: Some(started_at.clone()),
                finished_at: None,
                duration_ms: Some(cumulative_duration),
                error: None,
            },
        );

        let outcome = run_attempt(binary, job, job.timeout);
        cumulative_duration = cumulative_duration
            .saturating_add(u64::try_from(outcome.duration.as_millis()).unwrap_or(u64::MAX));
        let succeeded = outcome.success;
        let exit_code = outcome.exit_code;
        let error = outcome.error.clone();
        last_outcome = Some(outcome);
        last_exit_code = exit_code;

        if succeeded {
            let finished_at = now_string();
            set_checkpoint_entry(
                shared,
                job,
                CheckpointEntry {
                    id: job.id.clone(),
                    status: JobStatus::Succeeded,
                    exit_code,
                    attempts: final_attempts,
                    started_at: Some(started_at.clone()),
                    finished_at: Some(finished_at.clone()),
                    duration_ms: Some(cumulative_duration),
                    error: None,
                },
            );
            return build_job_result(
                job,
                "succeeded",
                exit_code,
                final_attempts,
                Some(started_at),
                Some(finished_at),
                cumulative_duration,
                last_outcome,
            );
        }
        if attempt < attempts_this_run {
            continue;
        }
        let finished_at = now_string();
        set_checkpoint_entry(
            shared,
            job,
            CheckpointEntry {
                id: job.id.clone(),
                status: JobStatus::Failed,
                exit_code,
                attempts: final_attempts,
                started_at: Some(started_at.clone()),
                finished_at: Some(finished_at.clone()),
                duration_ms: Some(cumulative_duration),
                error: error.clone(),
            },
        );
        return build_job_result(
            job,
            "failed",
            exit_code,
            final_attempts,
            Some(started_at),
            Some(finished_at),
            cumulative_duration,
            last_outcome,
        );
    }

    // `attempts_this_run` is at least one, so this is only a safety net.
    let finished_at = now_string();
    build_job_result(
        job,
        "failed",
        last_exit_code,
        final_attempts,
        Some(started_at),
        Some(finished_at),
        cumulative_duration,
        last_outcome,
    )
}

// ---------------------------------------------------------------------------
// Binary resolution
// ---------------------------------------------------------------------------

enum BinaryResolution {
    Found(PathBuf),
    Missing(String),
}

fn resolve_binary_candidate(value: &Path) -> Option<PathBuf> {
    let text = value.to_string_lossy();
    if text.contains('/') || text.contains('\\') {
        value.is_file().then(|| value.to_path_buf())
    } else {
        util::which(&text)
    }
}

fn resolve_binary(args: &BatchRunArgs) -> BinaryResolution {
    if let Some(bin) = &args.tbx_bin {
        return match resolve_binary_candidate(bin) {
            Some(path) => BinaryResolution::Found(path),
            None => BinaryResolution::Missing(format!(
                "tbx binary from --tbx-bin not found: {}",
                bin.display()
            )),
        };
    }
    if let Some(value) = std::env::var_os("TBX_BIN") {
        if !value.is_empty() {
            let path = PathBuf::from(value);
            return match resolve_binary_candidate(&path) {
                Some(found) => BinaryResolution::Found(found),
                None => BinaryResolution::Missing(format!(
                    "tbx binary from TBX_BIN not found: {}",
                    path.display()
                )),
            };
        }
    }
    if let Ok(current) = std::env::current_exe() {
        if let Some(name) = current.file_name().and_then(|name| name.to_str()) {
            if name == "tbx" || name == "tbx.exe" {
                return BinaryResolution::Found(current);
            }
        }
    }
    match util::which("tbx") {
        Some(path) => BinaryResolution::Found(path),
        None => BinaryResolution::Missing(
            "could not locate the tbx binary; pass --tbx-bin or set TBX_BIN".to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

fn job_result_data(result: &JobResult) -> Value {
    let cwd = result
        .cwd
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    json!({
        "index": result.index,
        "id": &result.id,
        "hash": &result.hash,
        "argv": &result.argv,
        "cwd": cwd,
        "retries": result.retries,
        "timeout": result.timeout,
        "status": result.status,
        "exit_code": result.exit_code,
        "attempts": result.attempts,
        "duration_ms": result.duration_ms,
        "started_at": &result.started_at,
        "finished_at": &result.finished_at,
        "stdout": &result.stdout,
        "stderr": &result.stderr,
        "stdout_truncated": result.stdout_truncated,
        "stderr_truncated": result.stderr_truncated,
        "error": &result.error,
    })
}

fn argv_display(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(|ch| ch.is_whitespace()) {
                format!("{arg:?}")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn emit_job_result(ctx: &TbxContext, result: &JobResult, total: usize) {
    if ctx.json {
        let data = job_result_data(result);
        let failed = result.status == "failed";
        let errors: Vec<String> = if failed {
            vec![result
                .error
                .clone()
                .unwrap_or_else(|| "job failed".to_string())]
        } else {
            Vec::new()
        };
        emit_json(&data, !failed, &[], &errors);
        return;
    }

    let position = result.index + 1;
    match result.status {
        "planned" => {
            let mut line = format!(
                "[{position}/{total}] planned {}: tbx {}",
                result.id,
                argv_display(&result.argv)
            );
            if let Some(cwd) = &result.cwd {
                line.push_str(&format!(" (cwd {})", cwd.display()));
            }
            line.push_str(&format!(
                " [retries={}, timeout={}]",
                result.retries,
                result
                    .timeout
                    .map(|seconds| format!("{seconds}s"))
                    .unwrap_or_else(|| "none".to_string())
            ));
            ctx.say(&line);
        }
        "skipped" => {
            ctx.say(&format!(
                "[{position}/{total}] skipped {} (already succeeded; attempts={})",
                result.id, result.attempts
            ));
        }
        "succeeded" => {
            ctx.say(&format!(
                "[{position}/{total}] succeeded {} (exit code {}, attempts={}, {} ms)",
                result.id,
                result
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                result.attempts,
                result.duration_ms
            ));
        }
        "failed" => {
            ctx.say(&format!(
                "[{position}/{total}] failed {} (exit code {}, attempts={}, {} ms): {}",
                result.id,
                result
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                result.attempts,
                result.duration_ms,
                result.error.as_deref().unwrap_or("job failed")
            ));
        }
        other => {
            ctx.say(&format!("[{position}/{total}] {other} {}", result.id));
        }
    }

    if result.status == "failed" || ctx.verbose {
        if let Some(stdout) = &result.stdout {
            if !stdout.is_empty() {
                ctx.say(&format!(
                    "    stdout{}:",
                    if result.stdout_truncated {
                        " (truncated)"
                    } else {
                        ""
                    }
                ));
                for line in stdout.lines() {
                    ctx.say(&format!("      {line}"));
                }
            }
        }
        if let Some(stderr) = &result.stderr {
            if !stderr.is_empty() {
                ctx.say(&format!(
                    "    stderr{}:",
                    if result.stderr_truncated {
                        " (truncated)"
                    } else {
                        ""
                    }
                ));
                for line in stderr.lines() {
                    ctx.say(&format!("      {line}"));
                }
            }
        }
    }
}

fn checkpoint_counts(checkpoint: &Checkpoint) -> (usize, usize, usize, usize) {
    let total = checkpoint.jobs.len();
    let succeeded = checkpoint
        .jobs
        .values()
        .filter(|entry| entry.status == JobStatus::Succeeded)
        .count();
    let failed = checkpoint
        .jobs
        .values()
        .filter(|entry| entry.status == JobStatus::Failed)
        .count();
    let running = checkpoint
        .jobs
        .values()
        .filter(|entry| entry.status == JobStatus::Running)
        .count();
    (total, succeeded, failed, running)
}

fn sorted_checkpoint_jobs(checkpoint: &Checkpoint) -> Vec<(&String, &CheckpointEntry)> {
    let mut rows: Vec<(&String, &CheckpointEntry)> = checkpoint.jobs.iter().collect();
    rows.sort_by(|a, b| a.1.id.cmp(&b.1.id).then_with(|| a.0.cmp(b.0)));
    rows
}

fn status_data(path: &Path, checkpoint: &Checkpoint) -> Value {
    let (total, succeeded, failed, running) = checkpoint_counts(checkpoint);
    let rows = sorted_checkpoint_jobs(checkpoint);
    let jobs: Vec<Value> = rows
        .iter()
        .map(|(hash, entry)| {
            json!({
                "hash": hash.as_str(),
                "id": &entry.id,
                "status": entry.status.as_str(),
                "exit_code": entry.exit_code,
                "attempts": entry.attempts,
                "started_at": &entry.started_at,
                "finished_at": &entry.finished_at,
                "duration_ms": entry.duration_ms,
                "error": &entry.error,
            })
        })
        .collect();
    json!({
        "checkpoint": path.display().to_string(),
        "version": checkpoint.version,
        "counts": {
            "total": total,
            "succeeded": succeeded,
            "failed": failed,
            "running": running,
            // Jobs are only recorded once they start, so queued jobs that have
            // never been seen are not represented here.
            "pending": 0,
        },
        "jobs": jobs,
    })
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn run_command(args: &BatchRunArgs, ctx: &TbxContext) -> Result<()> {
    if args.jobs == 0 {
        bail!("--jobs must be at least 1");
    }
    if args.resume && args.overwrite {
        bail!("--resume and --overwrite cannot be combined");
    }
    if let Some(retries) = args.retries {
        if retries > MAX_RETRIES {
            bail!("--retries {retries} is too large (maximum {MAX_RETRIES})");
        }
    }

    let cwd_base =
        fs::canonicalize(std::env::current_dir().context("determine the current directory")?)
            .context("resolve the current directory")?;
    let jobs = parse_manifest(&args.manifest, &cwd_base, args.retries, args.timeout)?;
    let run_started = Instant::now();

    let mut warnings: Vec<String> = Vec::new();
    let existing = load_checkpoint(&args.checkpoint)?;
    let fresh = match &existing {
        Some(_) => {
            if args.resume {
                false
            } else if args.overwrite {
                true
            } else {
                bail!(
                    "checkpoint {} already exists (use --resume to continue it or --overwrite to start fresh)",
                    args.checkpoint.display()
                );
            }
        }
        None => {
            if args.resume {
                warnings.push(format!(
                    "checkpoint {} does not exist; starting fresh",
                    args.checkpoint.display()
                ));
            }
            true
        }
    };
    let checkpoint = if fresh {
        Checkpoint::new()
    } else {
        existing.unwrap_or_else(Checkpoint::new)
    };

    let mut results: Vec<JobResult> = Vec::with_capacity(jobs.len());
    for job in &jobs {
        let entry = checkpoint.jobs.get(&job.hash);
        let skipped = entry
            .map(|item| item.status == JobStatus::Succeeded)
            .unwrap_or(false);
        results.push(planned_result(
            job,
            if skipped { "skipped" } else { "planned" },
            entry,
        ));
    }

    let binary = resolve_binary(args);
    let will_apply = args.apply && !ctx.dry_run;
    let mut errors: Vec<String> = Vec::new();
    let mut applied = false;

    if !will_apply {
        if let BinaryResolution::Missing(message) = &binary {
            warnings.push(format!("cannot resolve the tbx binary: {message}"));
        }
        if ctx.dry_run && args.apply {
            warnings.push("dry-run: no jobs were run".to_string());
        } else {
            warnings.push("preview only: no jobs were run (pass --apply to execute)".to_string());
        }
    } else {
        match &binary {
            BinaryResolution::Missing(message) => errors.push(message.clone()),
            BinaryResolution::Found(binary_path) => {
                let mut initialised = !fresh;
                if fresh {
                    match save_checkpoint(&args.checkpoint, &checkpoint) {
                        Ok(()) => initialised = true,
                        Err(error) => errors.push(format!(
                            "could not initialise checkpoint {}: {error:#}",
                            args.checkpoint.display()
                        )),
                    }
                }
                if initialised {
                    applied = true;
                    let runnable: Vec<usize> = results
                        .iter()
                        .enumerate()
                        .filter(|(_, result)| result.status == "planned")
                        .map(|(index, _)| index)
                        .collect();
                    if !runnable.is_empty() {
                        let shared = Shared {
                            checkpoint_path: args.checkpoint.clone(),
                            checkpoint: Mutex::new(checkpoint.clone()),
                            errors: Mutex::new(Vec::new()),
                        };
                        match rayon::ThreadPoolBuilder::new()
                            .num_threads(args.jobs)
                            .build()
                        {
                            Ok(pool) => {
                                let executed: Vec<JobResult> = pool.install(|| {
                                    runnable
                                        .par_iter()
                                        .map(|&index| {
                                            execute_job(&jobs[index], binary_path, &shared)
                                        })
                                        .collect()
                                });
                                for (slot, outcome) in runnable.iter().zip(executed) {
                                    results[*slot] = outcome;
                                }
                                errors.extend(shared.errors());
                            }
                            Err(error) => {
                                errors.push(format!("could not start worker pool: {error}"));
                            }
                        }
                    }
                }
            }
        }
    }

    let total = results.len();
    let succeeded = results
        .iter()
        .filter(|result| result.status == "succeeded")
        .count();
    let failed = results
        .iter()
        .filter(|result| result.status == "failed")
        .count();
    let skipped = results
        .iter()
        .filter(|result| result.status == "skipped")
        .count();
    let planned = results
        .iter()
        .filter(|result| result.status == "planned")
        .count();
    let jobs_run = succeeded + failed;

    let mut summary_errors = errors.clone();
    for result in results.iter().filter(|result| result.status == "failed") {
        let message = format!(
            "job {}: {}",
            result.id,
            result.error.as_deref().unwrap_or("job failed")
        );
        if !summary_errors.iter().any(|existing| existing == &message) {
            summary_errors.push(message);
        }
    }
    let ok = summary_errors.is_empty();
    let duration_ms = u64::try_from(run_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let summary = json!({
        "summary": true,
        "manifest": args.manifest.display().to_string(),
        "checkpoint": args.checkpoint.display().to_string(),
        "binary": match &binary {
            BinaryResolution::Found(path) => json!(path.display().to_string()),
            BinaryResolution::Missing(_) => Value::Null,
        },
        "applied": applied,
        "dry_run": ctx.dry_run,
        "resume": args.resume,
        "overwrite": args.overwrite,
        "jobs_total": total,
        "jobs_run": jobs_run,
        "succeeded": succeeded,
        "failed": failed,
        "skipped": skipped,
        "planned": planned,
        "duration_ms": duration_ms,
    });

    for result in &results {
        emit_job_result(ctx, result, total);
    }
    if ctx.json {
        emit_json(&summary, ok, &warnings, &summary_errors);
    } else {
        for warning in &warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        ctx.say(&format!(
            "batch {}: {} job(s), {} run, {} succeeded, {} failed, {} skipped, {} planned in {} ms",
            if applied { "finished" } else { "planned" },
            total,
            jobs_run,
            succeeded,
            failed,
            skipped,
            planned,
            duration_ms
        ));
    }

    if !ok {
        let count = summary_errors.len();
        let first = summary_errors
            .first()
            .cloned()
            .unwrap_or_else(|| "unknown error".to_string());
        bail!("batch failed: {count} problem(s) (first: {first})");
    }
    Ok(())
}

fn status_command(args: &BatchStatusArgs, ctx: &TbxContext) -> Result<()> {
    let checkpoint = load_checkpoint(&args.checkpoint)?.ok_or_else(|| {
        anyhow!(
            "checkpoint {} does not exist (run `tbx batch run` first)",
            args.checkpoint.display()
        )
    })?;
    if ctx.json {
        let data = status_data(&args.checkpoint, &checkpoint);
        emit_json(&data, true, &[], &[]);
        return Ok(());
    }

    let (total, succeeded, failed, running) = checkpoint_counts(&checkpoint);
    ctx.say(&format!("checkpoint: {}", args.checkpoint.display()));
    for (hash, entry) in sorted_checkpoint_jobs(&checkpoint) {
        ctx.say(&format!(
            "{}  {}  {}  exit={}  attempts={}  {} ms",
            entry.status.as_str(),
            entry.id,
            &hash[..hash.len().min(12)],
            entry
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string()),
            entry.attempts,
            entry.duration_ms.unwrap_or(0)
        ));
        if let Some(error) = &entry.error {
            ctx.say(&format!("    error: {error}"));
        }
    }
    ctx.say(&format!(
        "{} job(s): {} succeeded, {} failed, {} running, {} pending",
        total, succeeded, failed, running, 0
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use std::path::PathBuf;
    use std::time::Duration;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn write_manifest(dir: &Path, lines: &[Value]) -> PathBuf {
        let path = dir.join("jobs.jsonl");
        let mut text = String::new();
        for line in lines {
            text.push_str(&line.to_string());
            text.push('\n');
        }
        fs::write(&path, text).unwrap();
        path
    }

    fn run_args(manifest: &Path, checkpoint: &Path) -> BatchRunArgs {
        BatchRunArgs {
            manifest: manifest.to_path_buf(),
            jobs: 1,
            checkpoint: checkpoint.to_path_buf(),
            resume: false,
            overwrite: false,
            retries: None,
            timeout: None,
            tbx_bin: None,
            apply: false,
        }
    }

    fn status_args(checkpoint: &Path) -> BatchStatusArgs {
        BatchStatusArgs {
            checkpoint: checkpoint.to_path_buf(),
        }
    }

    fn read_checkpoint(path: &Path) -> Checkpoint {
        load_checkpoint(path)
            .unwrap()
            .expect("checkpoint must exist")
    }

    fn entry_with_id<'a>(checkpoint: &'a Checkpoint, id: &str) -> &'a CheckpointEntry {
        checkpoint
            .jobs
            .values()
            .find(|entry| entry.id == id)
            .expect("checkpoint entry must exist")
    }

    fn entry(
        id: &str,
        status: JobStatus,
        attempts: u32,
        exit_code: Option<i32>,
        duration_ms: u64,
    ) -> CheckpointEntry {
        CheckpointEntry {
            id: id.to_string(),
            status,
            exit_code,
            attempts,
            started_at: Some("start".to_string()),
            finished_at: (status != JobStatus::Running).then(|| "finish".to_string()),
            duration_ms: Some(duration_ms),
            error: (status == JobStatus::Failed).then(|| "boom".to_string()),
        }
    }

    fn manifest_error(dir: &Path, name: &str, text: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        let base = fs::canonicalize(dir).unwrap();
        let error = parse_manifest(&path, &base, None, None).unwrap_err();
        format!("{error:#}")
    }

    #[test]
    fn parse_manifest_supports_all_forms() {
        let dir = tmpdir("batch-parse-forms");
        fs::write(dir.join("input.txt"), "hello").unwrap();
        let manifest = write_manifest(
            &dir,
            &[
                json!({"id": "direct", "args": ["hash", "--json", "input.txt"], "retries": 2, "timeout": 30}),
                json!({"id": "command", "command": ["tbx", "convert", "a.png", "b.jpg"]}),
                json!({"id": "string-command", "command": "hash", "args": ["input.txt"]}),
                json!({"id": "tool-form", "tool": "hash", "file": "input.txt", "options": ["-r"]}),
                json!({"args": ["hash", "input.txt"]}),
                json!({"id": "stripped-args", "args": ["tbx", "hash", "input.txt"]}),
            ],
        );
        let base = fs::canonicalize(&dir).unwrap();
        let jobs = parse_manifest(&manifest, &base, None, None).unwrap();
        assert_eq!(jobs.len(), 6);
        let ids: Vec<&str> = jobs.iter().map(|job| job.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "direct",
                "command",
                "string-command",
                "tool-form",
                "job-5",
                "stripped-args"
            ]
        );
        assert_eq!(jobs[0].argv, strings(&["hash", "--json", "input.txt"]));
        assert_eq!(jobs[0].retries, 2);
        assert_eq!(jobs[0].timeout, Some(30));
        assert!(jobs[0].cwd.is_none());
        assert_eq!(jobs[1].argv, strings(&["convert", "a.png", "b.jpg"]));
        assert_eq!(jobs[2].argv, strings(&["hash", "input.txt"]));
        assert_eq!(jobs[3].argv, strings(&["hash", "input.txt", "-r"]));
        assert_eq!(jobs[4].argv, strings(&["hash", "input.txt"]));
        assert_eq!(jobs[5].argv, strings(&["hash", "input.txt"]));
        for job in &jobs {
            assert_eq!(job.hash.len(), 64, "hash for {}", job.id);
            assert!(job.hash.chars().all(|ch| ch.is_ascii_hexdigit()));
        }
        let unique: HashSet<&str> = jobs.iter().map(|job| job.hash.as_str()).collect();
        assert_eq!(unique.len(), jobs.len());
    }

    #[test]
    fn parse_manifest_rejects_bad_jobs() {
        let dir = tmpdir("batch-parse-reject");
        let cases = [
            (
                json!({"command": "hash input.txt"}),
                "shell strings are not supported",
            ),
            (json!({"args": ["hash", "x"], "extra": 1}), "unknown field"),
            (
                json!({"id": "x", "args": ["/bin/sh", "-c", "echo"]}),
                "invalid tbx subcommand",
            ),
            (
                json!({"id": "x", "args": ["hash", "x"], "retries": -1}),
                "non-negative integer",
            ),
            (json!({"tool": "hash", "args": ["x"]}), "not both"),
            (json!({"file": "x"}), "requires \"tool\""),
            (json!({"id": "x", "args": []}), "no arguments"),
            (json!({"id": "x", "command": ["tbx"]}), "no tbx subcommand"),
            (
                json!({"id": "x", "args": ["hash", "a\u{0}b"]}),
                "must not contain NUL",
            ),
            (
                json!({"id": "x", "args": ["hash"], "options": ["-r"]}),
                "requires \"tool\"",
            ),
        ];
        for (index, (value, expected)) in cases.iter().enumerate() {
            let name = format!("bad-{index}.jsonl");
            let message = manifest_error(&dir, &name, &value.to_string());
            assert!(
                message.contains(expected),
                "case {index}: expected {expected:?}, got {message}"
            );
        }

        let message = manifest_error(&dir, "malformed.jsonl", "{not json}");
        assert!(message.contains("invalid JSON"), "{message}");

        let message = manifest_error(&dir, "empty.jsonl", "\n \n");
        assert!(message.contains("contains no jobs"), "{message}");

        let message = manifest_error(
            &dir,
            "duplicate.jsonl",
            &format!(
                "{}\n{}\n",
                json!({"id": "dup", "args": ["hash"]}),
                json!({"id": "dup", "args": ["verify"]})
            ),
        );
        assert!(message.contains("duplicate job id"), "{message}");

        let missing_cwd = dir.join("missing-cwd");
        let message = manifest_error(
            &dir,
            "bad-cwd.jsonl",
            &json!({"id": "x", "args": ["hash"], "cwd": missing_cwd.to_string_lossy()}).to_string(),
        );
        assert!(message.contains("resolve cwd"), "{message}");
    }

    #[test]
    fn parse_manifest_file_hash_and_overrides() {
        let dir = tmpdir("batch-hash");
        fs::write(dir.join("input.txt"), "one").unwrap();
        let manifest = write_manifest(
            &dir,
            &[
                json!({"id": "hash-me", "tool": "hash", "file": "input.txt", "options": ["--json"], "timeout": 30}),
            ],
        );
        let base = fs::canonicalize(&dir).unwrap();
        let mut jobs = parse_manifest(&manifest, &base, None, None).unwrap();
        let first = jobs.remove(0);
        assert_eq!(first.cwd, None);
        assert_eq!(first.timeout, Some(30));
        assert_eq!(first.retries, 0);
        let same = {
            let mut jobs = parse_manifest(&manifest, &base, None, None).unwrap();
            jobs.remove(0)
        };
        assert_eq!(first.hash, same.hash);

        let retried = {
            let mut jobs = parse_manifest(&manifest, &base, Some(3), None).unwrap();
            jobs.remove(0)
        };
        assert_eq!(retried.retries, 3);
        assert_eq!(retried.hash, first.hash, "retries must not change identity");

        let bounded = {
            let mut jobs = parse_manifest(&manifest, &base, None, Some(5)).unwrap();
            jobs.remove(0)
        };
        assert_eq!(bounded.timeout, Some(5));
        assert_ne!(bounded.hash, first.hash);

        let untimed = {
            let mut jobs = parse_manifest(&manifest, &base, None, Some(0)).unwrap();
            jobs.remove(0)
        };
        assert_eq!(untimed.timeout, None);
        assert_ne!(untimed.hash, first.hash);

        fs::write(dir.join("input.txt"), "two").unwrap();
        let changed = {
            let mut jobs = parse_manifest(&manifest, &base, None, None).unwrap();
            jobs.remove(0)
        };
        assert_ne!(
            changed.hash, first.hash,
            "file contents must change identity"
        );
    }

    #[test]
    fn generated_ids_avoid_explicit_collisions() {
        let dir = tmpdir("batch-generated-ids");
        let manifest = write_manifest(
            &dir,
            &[
                json!({"id": "job-2", "args": ["hash"]}),
                json!({"args": ["hash"]}),
            ],
        );
        let base = fs::canonicalize(&dir).unwrap();
        let jobs = parse_manifest(&manifest, &base, None, None).unwrap();
        assert_eq!(jobs[0].id, "job-2");
        assert_eq!(jobs[1].id, "job-2-2");
    }

    #[test]
    fn run_rejects_invalid_parallelism_and_retries() {
        let dir = tmpdir("batch-args");
        let manifest = write_manifest(&dir, &[json!({"id": "x", "args": ["hash"]})]);
        let checkpoint = dir.join("batch.state");
        let ctx = test_ctx();
        let mut args = run_args(&manifest, &checkpoint);
        args.jobs = 0;
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("--jobs"));
        let mut args = run_args(&manifest, &checkpoint);
        args.retries = Some(1001);
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("--retries"));
    }

    #[test]
    fn run_true_jobs_and_status() {
        let Some(binary) = util::which("true") else {
            eprintln!("skipping: no true binary on PATH");
            return;
        };
        let dir = tmpdir("batch-true");
        let manifest = write_manifest(
            &dir,
            &[
                json!({"id": "two", "args": ["second"]}),
                json!({"id": "one", "args": ["first"]}),
            ],
        );
        let checkpoint_path = dir.join("batch.state");
        let mut args = run_args(&manifest, &checkpoint_path);
        args.apply = true;
        args.jobs = 2;
        args.tbx_bin = Some(binary);
        let ctx = test_ctx();
        run_command(&args, &ctx).unwrap();

        let checkpoint = read_checkpoint(&checkpoint_path);
        assert_eq!(checkpoint.version, 1);
        assert_eq!(checkpoint.jobs.len(), 2);
        for id in ["one", "two"] {
            let entry = entry_with_id(&checkpoint, id);
            assert_eq!(entry.status, JobStatus::Succeeded);
            assert_eq!(entry.exit_code, Some(0));
            assert_eq!(entry.attempts, 1);
            assert!(entry.started_at.is_some());
            assert!(entry.finished_at.is_some());
            assert!(entry.error.is_none());
        }

        let data = status_data(&checkpoint_path, &checkpoint);
        assert_eq!(data["counts"]["total"].as_u64(), Some(2));
        assert_eq!(data["counts"]["succeeded"].as_u64(), Some(2));
        assert_eq!(data["counts"]["failed"].as_u64(), Some(0));
        assert_eq!(data["counts"]["running"].as_u64(), Some(0));
        assert_eq!(data["counts"]["pending"].as_u64(), Some(0));
        let rows = data["jobs"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"].as_str(), Some("one"));
        assert_eq!(rows[1]["id"].as_str(), Some("two"));

        status_command(&status_args(&checkpoint_path), &ctx).unwrap();
        let error = status_command(&status_args(&dir.join("missing.state")), &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("does not exist"));
    }

    #[test]
    fn run_failure_and_retries() {
        let Some(binary) = util::which("false") else {
            eprintln!("skipping: no false binary on PATH");
            return;
        };
        let dir = tmpdir("batch-false");
        let manifest = write_manifest(&dir, &[json!({"id": "fails", "args": ["x"], "retries": 2})]);
        let checkpoint_path = dir.join("batch.state");
        let mut args = run_args(&manifest, &checkpoint_path);
        args.apply = true;
        args.tbx_bin = Some(binary.clone());
        let ctx = test_ctx();
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("batch failed"));

        let checkpoint = read_checkpoint(&checkpoint_path);
        let failed = entry_with_id(&checkpoint, "fails");
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.exit_code, Some(1));
        assert_eq!(failed.attempts, 3);
        assert!(failed
            .error
            .as_deref()
            .unwrap_or("")
            .contains("command failed"));
        assert!(failed.finished_at.is_some());

        // The global --retries flag overrides the manifest's retry count.
        let retry_manifest =
            write_manifest(&dir, &[json!({"id": "fails", "args": ["x"], "retries": 5})]);
        let retry_checkpoint = dir.join("batch-retry.state");
        let mut args = run_args(&retry_manifest, &retry_checkpoint);
        args.apply = true;
        args.tbx_bin = Some(binary);
        args.retries = Some(1);
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("batch failed"));
        let checkpoint = read_checkpoint(&retry_checkpoint);
        let failed = entry_with_id(&checkpoint, "fails");
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.attempts, 2);
    }

    #[test]
    fn run_timeout_kills_child_and_records_failure() {
        let Some(binary) = util::which("sleep") else {
            eprintln!("skipping: no sleep binary on PATH");
            return;
        };
        let dir = tmpdir("batch-timeout");
        let manifest = write_manifest(&dir, &[json!({"id": "slow", "args": ["30"]})]);
        let checkpoint_path = dir.join("batch.state");
        let mut args = run_args(&manifest, &checkpoint_path);
        args.apply = true;
        args.tbx_bin = Some(binary);
        args.timeout = Some(1);
        let ctx = test_ctx();
        let started = Instant::now();
        let error = run_command(&args, &ctx).unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            format!("{error:#}").contains("timed out after 1 second"),
            "{error:#}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "timeout took {elapsed:?}"
        );
        let checkpoint = read_checkpoint(&checkpoint_path);
        let failed = entry_with_id(&checkpoint, "slow");
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.exit_code, None);
        assert_eq!(failed.attempts, 1);
        assert!(failed
            .error
            .as_deref()
            .unwrap_or("")
            .contains("timed out after 1 second"));
    }

    #[test]
    fn preview_does_not_execute_or_write_checkpoint() {
        let Some(binary) = util::which("touch") else {
            eprintln!("skipping: no touch binary on PATH");
            return;
        };
        let dir = tmpdir("batch-preview");
        let workdir = dir.join("work");
        fs::create_dir_all(&workdir).unwrap();
        let manifest = write_manifest(
            &dir,
            &[json!({"id": "touch", "args": ["marker"], "cwd": workdir.to_string_lossy()})],
        );
        let checkpoint_path = dir.join("batch.state");
        let marker = workdir.join("marker");
        let ctx = test_ctx();
        let mut args = run_args(&manifest, &checkpoint_path);
        args.tbx_bin = Some(binary);

        run_command(&args, &ctx).unwrap();
        assert!(!marker.exists());
        assert!(!checkpoint_path.exists());

        let mut dry_ctx = test_ctx();
        dry_ctx.dry_run = true;
        args.apply = true;
        run_command(&args, &dry_ctx).unwrap();
        assert!(!marker.exists());
        assert!(!checkpoint_path.exists());

        run_command(&args, &ctx).unwrap();
        assert!(marker.exists());
        assert!(checkpoint_path.exists());
    }

    #[test]
    fn resume_skips_succeeded_jobs_and_retries_failed() {
        let Some(binary) = util::which("touch") else {
            eprintln!("skipping: no touch binary on PATH");
            return;
        };
        let dir = tmpdir("batch-resume");
        let manifest = write_manifest(
            &dir,
            &[json!({"id": "done", "args": ["marker"], "cwd": dir.to_string_lossy()})],
        );
        let base = fs::canonicalize(&dir).unwrap();
        let jobs = parse_manifest(&manifest, &base, None, None).unwrap();
        let checkpoint_path = dir.join("batch.state");
        let mut checkpoint = Checkpoint::new();
        checkpoint.jobs.insert(
            jobs[0].hash.clone(),
            entry("done", JobStatus::Succeeded, 1, Some(0), 1000),
        );
        save_checkpoint(&checkpoint_path, &checkpoint).unwrap();

        let ctx = test_ctx();
        let mut args = run_args(&manifest, &checkpoint_path);
        args.apply = true;
        args.resume = true;
        args.tbx_bin = Some(binary.clone());
        run_command(&args, &ctx).unwrap();
        assert!(!dir.join("marker").exists());
        let after = read_checkpoint(&checkpoint_path);
        let skipped = entry_with_id(&after, "done");
        assert_eq!(skipped.status, JobStatus::Succeeded);
        assert_eq!(skipped.attempts, 1);
        assert_eq!(skipped.started_at.as_deref(), Some("start"));

        let retry_manifest = write_manifest(
            &dir,
            &[json!({"id": "retry", "args": ["marker"], "cwd": dir.to_string_lossy()})],
        );
        let retry_jobs = parse_manifest(&retry_manifest, &base, None, None).unwrap();
        let retry_checkpoint_path = dir.join("retry.state");
        let mut checkpoint = Checkpoint::new();
        checkpoint.jobs.insert(
            retry_jobs[0].hash.clone(),
            entry("retry", JobStatus::Failed, 2, Some(1), 20),
        );
        save_checkpoint(&retry_checkpoint_path, &checkpoint).unwrap();

        let mut args = run_args(&retry_manifest, &retry_checkpoint_path);
        args.apply = true;
        args.resume = true;
        args.tbx_bin = Some(binary);
        run_command(&args, &ctx).unwrap();
        assert!(dir.join("marker").exists());
        let after = read_checkpoint(&retry_checkpoint_path);
        let retried = entry_with_id(&after, "retry");
        assert_eq!(retried.status, JobStatus::Succeeded);
        assert_eq!(retried.attempts, 3);
        assert!(retried.error.is_none());
    }

    #[test]
    fn existing_checkpoint_requires_resume_or_overwrite() {
        let Some(binary) = util::which("touch") else {
            eprintln!("skipping: no touch binary on PATH");
            return;
        };
        let dir = tmpdir("batch-overwrite");
        let manifest = write_manifest(
            &dir,
            &[json!({"id": "touch", "args": ["marker"], "cwd": dir.to_string_lossy()})],
        );
        let checkpoint_path = dir.join("batch.state");
        save_checkpoint(&checkpoint_path, &Checkpoint::new()).unwrap();
        let ctx = test_ctx();
        let mut args = run_args(&manifest, &checkpoint_path);
        args.apply = true;
        args.tbx_bin = Some(binary.clone());

        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("already exists"));
        assert!(!dir.join("marker").exists());

        args.apply = false;
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("already exists"));

        args.apply = true;
        args.overwrite = true;
        run_command(&args, &ctx).unwrap();
        assert!(dir.join("marker").exists());
        let checkpoint = read_checkpoint(&checkpoint_path);
        assert_eq!(
            entry_with_id(&checkpoint, "touch").status,
            JobStatus::Succeeded
        );

        // --resume with a missing checkpoint starts fresh.
        fs::remove_file(dir.join("marker")).unwrap();
        let fresh_checkpoint = dir.join("fresh.state");
        let mut args = run_args(&manifest, &fresh_checkpoint);
        args.apply = true;
        args.resume = true;
        args.tbx_bin = Some(binary);
        run_command(&args, &ctx).unwrap();
        assert!(dir.join("marker").exists());
        assert!(fresh_checkpoint.exists());
    }

    #[test]
    fn missing_binary_preview_warns_and_apply_errors() {
        let dir = tmpdir("batch-missing-bin");
        let manifest = write_manifest(&dir, &[json!({"id": "x", "args": ["hash"]})]);
        let checkpoint_path = dir.join("batch.state");
        let ctx = test_ctx();
        let mut args = run_args(&manifest, &checkpoint_path);
        args.tbx_bin = Some(dir.join("definitely-not-a-binary"));
        run_command(&args, &ctx).unwrap();
        assert!(!checkpoint_path.exists());

        args.apply = true;
        let error = run_command(&args, &ctx).unwrap_err();
        assert!(format!("{error:#}").contains("--tbx-bin"), "{error:#}");
        assert!(!checkpoint_path.exists());
    }

    #[test]
    fn run_attempt_captures_output_and_bounds_it() {
        if let Some(echo) = util::which("echo") {
            let job = JobSpec {
                index: 0,
                id: "echo".to_string(),
                argv: vec!["hello".to_string()],
                cwd: None,
                retries: 0,
                timeout: None,
                hash: "test".to_string(),
            };
            let outcome = run_attempt(&echo, &job, None);
            assert!(outcome.success, "{outcome:?}");
            assert_eq!(outcome.exit_code, Some(0));
            assert!(outcome.stdout.contains("hello"));
            assert!(!outcome.stdout_truncated);
            assert!(outcome.error.is_none());
        }
        if let Some(cat) = util::which("cat") {
            let dir = tmpdir("batch-capture");
            let big = dir.join("big.bin");
            fs::write(&big, vec![b'a'; CAPTURE_LIMIT + 4096]).unwrap();
            let job = JobSpec {
                index: 0,
                id: "cat".to_string(),
                argv: vec![big.to_string_lossy().to_string()],
                cwd: None,
                retries: 0,
                timeout: None,
                hash: "test".to_string(),
            };
            let outcome = run_attempt(&cat, &job, None);
            assert!(outcome.success, "{outcome:?}");
            assert!(outcome.stdout_truncated);
            assert_eq!(outcome.stdout.len(), CAPTURE_LIMIT);
        }
    }

    #[test]
    fn checkpoint_roundtrip_and_validation() {
        let dir = tmpdir("batch-checkpoint");
        let path = dir.join("batch.state");
        let mut checkpoint = Checkpoint::new();
        checkpoint.jobs.insert(
            "a".repeat(64),
            entry("first", JobStatus::Succeeded, 1, Some(0), 123),
        );
        checkpoint.jobs.insert(
            "b".repeat(64),
            entry("second", JobStatus::Running, 2, None, 50),
        );
        save_checkpoint(&path, &checkpoint).unwrap();
        let loaded = read_checkpoint(&path);
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.jobs.len(), 2);
        let first = loaded.jobs.get(&"a".repeat(64)).unwrap();
        assert_eq!(first.id, "first");
        assert_eq!(first.status, JobStatus::Succeeded);
        assert_eq!(first.exit_code, Some(0));
        assert_eq!(first.attempts, 1);
        assert_eq!(first.duration_ms, Some(123));
        assert_eq!(first.started_at.as_deref(), Some("start"));
        assert_eq!(first.finished_at.as_deref(), Some("finish"));
        let second = loaded.jobs.get(&"b".repeat(64)).unwrap();
        assert_eq!(second.status, JobStatus::Running);
        assert_eq!(second.finished_at, None);
        assert_eq!(second.exit_code, None);

        fs::write(&path, r#"{"version":2,"jobs":{}}"#).unwrap();
        let error = load_checkpoint(&path).unwrap_err();
        assert!(format!("{error:#}").contains("unsupported version"));

        fs::write(&path, r#"{"version":1,"jobs":[]}"#).unwrap();
        let error = load_checkpoint(&path).unwrap_err();
        assert!(format!("{error:#}").contains("\"jobs\""), "{error:#}");

        fs::write(&path, "not json").unwrap();
        let error = load_checkpoint(&path).unwrap_err();
        assert!(format!("{error:#}").contains("parse checkpoint"));
    }

    #[test]
    fn status_counts_all_states() {
        let path = PathBuf::from("/tmp/batch-status-test.state");
        let mut checkpoint = Checkpoint::new();
        checkpoint.jobs.insert(
            "1".repeat(64),
            entry("alpha", JobStatus::Succeeded, 1, Some(0), 10),
        );
        checkpoint.jobs.insert(
            "2".repeat(64),
            entry("beta", JobStatus::Failed, 2, Some(1), 20),
        );
        checkpoint.jobs.insert(
            "3".repeat(64),
            entry("gamma", JobStatus::Running, 1, None, 5),
        );
        let data = status_data(&path, &checkpoint);
        assert_eq!(data["counts"]["total"].as_u64(), Some(3));
        assert_eq!(data["counts"]["succeeded"].as_u64(), Some(1));
        assert_eq!(data["counts"]["failed"].as_u64(), Some(1));
        assert_eq!(data["counts"]["running"].as_u64(), Some(1));
        assert_eq!(data["counts"]["pending"].as_u64(), Some(0));
        let rows = data["jobs"].as_array().unwrap();
        let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["alpha", "beta", "gamma"]);
    }
}
