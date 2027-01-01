//! `tbx doctor`: diagnose the tbx installation, external tools and providers.
//!
//! The report is assembled from a [`DoctorEnv`] snapshot (environment variables,
//! `PATH` and working directory) so it can be generated and tested offline.
//! Secret environment values are never placed in the report: only variable
//! names and presence are exposed, and provider errors are scrubbed.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use clap::Args;
use serde_json::{json, Value};
use tbx_ai_core::Provider;
use tbx_core::json::emit_json;
use tbx_core::{Context, Tool};

use crate::ai::ProviderArg;
use crate::util::human_bytes;

/// External programs reported by `tbx doctor`, in display order.
pub const KNOWN_BINARIES: &[&str] = &[
    "ffmpeg",
    "ffprobe",
    "whisper-cli",
    "whisper",
    "tesseract",
    "pdftoppm",
    "ocrmypdf",
    "pdftotext",
    "cwebp",
    "pandoc",
    "markitdown",
    "docling",
    "yt-dlp",
    "chromium",
    "google-chrome",
    "chrome",
    "git",
    "age",
    "zstd",
];

/// Environment variables that influence tbx configuration.
pub const KNOWN_ENV_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_MODEL",
    "OLLAMA_API_KEY",
    "OLLAMA_HOST",
    "OLLAMA_MODEL",
    "TBX_AI_API_KEY",
    "TBX_AI_BASE_URL",
    "TBX_AI_MODEL",
    "TBX_AI_PROVIDER",
    "TBX_AI_TIMEOUT",
    "TBX_CWEBP",
    "TBX_WHISPER_BIN",
    "TBX_WHISPER_MODEL",
];

/// Default search index files inspected relative to the working directory.
pub const INDEX_PATHS: &[&str] = &[".tbx-search.db", ".tbx/ai.sqlite"];

/// Directory holding tbx state.
pub const INDEX_DIR: &str = ".tbx";

/// Timeout used for the provider reachability probe (short by design).
pub const PROBE_TIMEOUT_SECS: u64 = 3;

const ENV_PREFIXES: &[&str] = &["TBX_", "OLLAMA_", "OPENAI_"];

/// `tbx doctor` arguments.
#[derive(Args, Debug, Clone)]
pub struct DoctorArgs {
    /// Skip network checks (provider reachability and model list)
    #[arg(long)]
    pub offline: bool,

    /// AI provider to check (defaults to TBX_AI_PROVIDER, then ollama)
    #[arg(long, value_enum, ignore_case = true, value_name = "PROVIDER")]
    pub provider: Option<ProviderArg>,

    /// Model to report (defaults to the provider configuration)
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Provider base URL (defaults to TBX_AI_BASE_URL, OLLAMA_HOST or OPENAI_BASE_URL)
    #[arg(long, value_name = "URL")]
    pub base_url: Option<String>,
}

impl DoctorArgs {
    /// An offline invocation, useful for tests and pure report generation.
    pub fn offline() -> Self {
        Self {
            offline: true,
            provider: None,
            model: None,
            base_url: None,
        }
    }
}

/// `tbx doctor` tool.
#[derive(Debug, Clone)]
pub struct DoctorTool {
    pub args: DoctorArgs,
}

impl Tool for DoctorTool {
    fn name(&self) -> &'static str {
        "doctor"
    }

    fn description(&self) -> &'static str {
        "Diagnose external tools, AI provider configuration, indexes and environment"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        let report = build_report(&self.args);
        if ctx.json {
            emit_json(&report.to_json(), true, &report.warnings, &[]);
        } else {
            ctx.say(render_human(&report).trim_end());
        }
        Ok(())
    }
}

/// A configuration environment variable (never its value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvStatus {
    pub name: String,
    pub present: bool,
    pub secret: bool,
}

impl EnvStatus {
    /// Whether the value must never be displayed.
    pub fn masked(&self) -> bool {
        self.secret
    }
}

/// Detection result for one external program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryStatus {
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
}

impl BinaryStatus {
    pub fn found(&self) -> bool {
        self.path.is_some()
    }
}

/// AI configuration resolution and (unless offline) reachability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiReport {
    pub provider: String,
    pub provider_source: String,
    pub model: String,
    pub model_source: String,
    pub base_url: String,
    pub base_url_source: String,
    pub api_key_present: bool,
    pub api_key_source: Option<String>,
    pub checked: bool,
    pub reachable: Option<bool>,
    pub models: Vec<String>,
    pub error: Option<String>,
}

/// Result of probing a provider's model listing endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiProbe {
    pub reachable: bool,
    pub models: Vec<String>,
    pub error: Option<String>,
}

/// Status of one SQLite index path (or the `.tbx` state directory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatus {
    pub path: String,
    /// `file` or `directory`.
    pub kind: String,
    pub exists: bool,
    pub size_bytes: Option<u64>,
    /// `Some(true)` only when the file starts with the SQLite 3 signature.
    pub sqlite: Option<bool>,
    pub writable: Option<bool>,
    /// `ok`, `missing`, `not-sqlite`, `not-a-file`, `not-a-directory`,
    /// `read-only` or `unreadable`.
    pub status: String,
    pub detail: Option<String>,
}

/// Free space information for a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskStatus {
    pub path: String,
    pub filesystem: Option<String>,
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub error: Option<String>,
}

/// Complete diagnostic report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub offline: bool,
    pub env: Vec<EnvStatus>,
    pub cwd: String,
    pub cwd_writable: Option<bool>,
    pub home: Option<String>,
    pub disk: Vec<DiskStatus>,
    pub binaries: Vec<BinaryStatus>,
    pub ai: AiReport,
    pub indexes: Vec<IndexStatus>,
    pub warnings: Vec<String>,
}

impl DoctorReport {
    /// Serializable JSON representation (one line once printed as an envelope).
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version,
            "os": self.os,
            "arch": self.arch,
            "offline": self.offline,
            "env": {
                "cwd": self.cwd,
                "cwd_writable": self.cwd_writable,
                "home": self.home,
                "vars": self.env.iter().map(|item| json!({
                    "name": item.name,
                    "present": item.present,
                    "secret": item.secret,
                })).collect::<Vec<_>>(),
            },
            "disk": self.disk.iter().map(|item| json!({
                "path": item.path,
                "filesystem": item.filesystem,
                "total_bytes": item.total_bytes,
                "available_bytes": item.available_bytes,
                "error": item.error,
            })).collect::<Vec<_>>(),
            "binaries": self.binaries.iter().map(|item| json!({
                "name": item.name,
                "found": item.found(),
                "path": item.path,
                "version": item.version,
            })).collect::<Vec<_>>(),
            "ai": {
                "provider": self.ai.provider,
                "provider_source": self.ai.provider_source,
                "model": self.ai.model,
                "model_source": self.ai.model_source,
                "base_url": self.ai.base_url,
                "base_url_source": self.ai.base_url_source,
                "api_key_present": self.ai.api_key_present,
                "api_key_source": self.ai.api_key_source,
                "checked": self.ai.checked,
                "reachable": self.ai.reachable,
                "models": self.ai.models,
                "error": self.ai.error,
            },
            "indexes": self.indexes.iter().map(|item| json!({
                "path": item.path,
                "kind": item.kind,
                "exists": item.exists,
                "size_bytes": item.size_bytes,
                "sqlite": item.sqlite,
                "writable": item.writable,
                "status": item.status,
                "detail": item.detail,
            })).collect::<Vec<_>>(),
            "warnings": self.warnings,
        })
    }
}

/// Snapshot of the process environment used to build a report.
///
/// Only configuration-related variables are captured. Tests can construct a
/// snapshot directly instead of mutating process-wide environment variables.
#[derive(Debug, Clone)]
pub struct DoctorEnv {
    pub vars: BTreeMap<String, String>,
    pub path_dirs: Vec<PathBuf>,
    pub cwd: PathBuf,
    pub home: Option<PathBuf>,
}

impl DoctorEnv {
    /// Create a snapshot from the current process.
    pub fn from_process() -> Self {
        let mut vars = BTreeMap::new();
        for (key, value) in env::vars_os() {
            let (Some(key), Some(value)) = (key.to_str(), value.to_str()) else {
                continue;
            };
            if relevant_env_name(key) {
                vars.insert(key.to_string(), value.to_string());
            }
        }
        let path_dirs = env::var_os("PATH")
            .map(|value| env::split_paths(&value).collect())
            .unwrap_or_default();
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        Self {
            vars,
            path_dirs,
            cwd,
            home,
        }
    }

    /// Build a snapshot explicitly (constructor useful for tests and embedding).
    pub fn new(
        cwd: PathBuf,
        path_dirs: Vec<PathBuf>,
        home: Option<PathBuf>,
        vars: BTreeMap<String, String>,
    ) -> Self {
        Self {
            vars,
            path_dirs,
            cwd,
            home,
        }
    }

    /// Read a configuration variable, ignoring unset or blank values.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars
            .get(name)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// Whether an environment variable name belongs to tbx configuration.
pub fn relevant_env_name(name: &str) -> bool {
    KNOWN_ENV_VARS.contains(&name) || ENV_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Whether an environment variable name suggests secret material.
pub fn env_is_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "AUTH",
    ]
    .iter()
    .any(|marker| upper.contains(marker))
}

/// Configuration variable names and presence; values are never included.
pub fn env_statuses(vars: &BTreeMap<String, String>) -> Vec<EnvStatus> {
    let mut names: BTreeSet<String> = KNOWN_ENV_VARS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for name in vars.keys() {
        if relevant_env_name(name) {
            names.insert(name.clone());
        }
    }
    names
        .into_iter()
        .map(|name| EnvStatus {
            present: vars.contains_key(&name),
            secret: env_is_secret(&name),
            name,
        })
        .collect()
}

/// Build a report from the current process environment.
pub fn build_report(args: &DoctorArgs) -> DoctorReport {
    collect_report(args, &DoctorEnv::from_process())
}

/// Build a report from an explicit environment snapshot.
pub fn collect_report(args: &DoctorArgs, env: &DoctorEnv) -> DoctorReport {
    let (ai, warnings) = resolve_ai_with_warnings(args, env);
    let binaries = detect_binaries(env);
    let indexes = index_statuses(env);
    let env_vars = env_statuses(&env.vars);
    let cwd_writable = if env.cwd.is_dir() {
        Some(probe_writable(&env.cwd))
    } else {
        None
    };
    let disk = vec![disk_free(&env.cwd)];
    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        offline: args.offline,
        env: env_vars,
        cwd: env.cwd.display().to_string(),
        cwd_writable,
        home: env.home.as_ref().map(|path| path.display().to_string()),
        disk,
        binaries,
        ai,
        indexes,
        warnings,
    }
}

/// Resolve the configured provider from flags, environment and default.
///
/// Returns `(provider, source, warning)` where context-specific warning is set
/// when `TBX_AI_PROVIDER` is not a recognized provider name.
pub fn resolve_provider(
    args: &DoctorArgs,
    env: &DoctorEnv,
) -> (ProviderArg, String, Option<String>) {
    if let Some(provider) = args.provider {
        return (provider, "flag".to_string(), None);
    }
    if let Some(raw) = env.get("TBX_AI_PROVIDER") {
        if let Some(provider) = parse_provider(raw) {
            return (provider, "env:TBX_AI_PROVIDER".to_string(), None);
        }
        return (
            ProviderArg::Ollama,
            "default".to_string(),
            Some(
                "ignoring invalid TBX_AI_PROVIDER value (expected 'ollama' or 'openai')"
                    .to_string(),
            ),
        );
    }
    (ProviderArg::Ollama, "default".to_string(), None)
}

fn parse_provider(value: &str) -> Option<ProviderArg> {
    match value.trim().to_ascii_lowercase().as_str() {
        "ollama" => Some(ProviderArg::Ollama),
        "openai" | "openai-compatible" | "openai_compatible" => Some(ProviderArg::Openai),
        _ => None,
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn provider_model_env(provider: Provider) -> &'static str {
    match provider {
        Provider::Ollama => "OLLAMA_MODEL",
        Provider::OpenAi => "OPENAI_MODEL",
    }
}

fn provider_base_url_env(provider: Provider) -> &'static str {
    match provider {
        Provider::Ollama => "OLLAMA_HOST",
        Provider::OpenAi => "OPENAI_BASE_URL",
    }
}

fn provider_api_key_env(provider: Provider) -> &'static str {
    match provider {
        Provider::Ollama => "OLLAMA_API_KEY",
        Provider::OpenAi => "OPENAI_API_KEY",
    }
}

fn resolve_model(args: &DoctorArgs, env: &DoctorEnv, provider: Provider) -> (String, String) {
    if let Some(value) = non_empty(args.model.as_deref()) {
        return (value.to_string(), "flag".to_string());
    }
    if let Some(value) = env.get("TBX_AI_MODEL") {
        return (value.to_string(), "env:TBX_AI_MODEL".to_string());
    }
    let name = provider_model_env(provider);
    if let Some(value) = env.get(name) {
        return (value.to_string(), format!("env:{name}"));
    }
    (provider.default_model().to_string(), "default".to_string())
}

fn resolve_base_url(args: &DoctorArgs, env: &DoctorEnv, provider: Provider) -> (String, String) {
    let (raw, source) = if let Some(value) = non_empty(args.base_url.as_deref()) {
        (value.to_string(), "flag".to_string())
    } else if let Some(value) = env.get("TBX_AI_BASE_URL") {
        (value.to_string(), "env:TBX_AI_BASE_URL".to_string())
    } else {
        let name = provider_base_url_env(provider);
        if let Some(value) = env.get(name) {
            (value.to_string(), format!("env:{name}"))
        } else {
            (
                provider.default_base_url().to_string(),
                "default".to_string(),
            )
        }
    };
    let trimmed = raw.trim().trim_end_matches('/');
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    (normalized, source)
}

fn resolve_api_key(env: &DoctorEnv, provider: Provider) -> Option<String> {
    env.get("TBX_AI_API_KEY")
        .or_else(|| env.get(provider_api_key_env(provider)))
        .map(str::to_string)
}

fn api_key_source(env: &DoctorEnv, provider: Provider) -> Option<String> {
    if env.get("TBX_AI_API_KEY").is_some() {
        Some("env:TBX_AI_API_KEY".to_string())
    } else {
        let name = provider_api_key_env(provider);
        env.get(name).map(|_| format!("env:{name}"))
    }
}

/// Resolve AI configuration from flags/environment; never performs network I/O.
pub fn resolve_ai(args: &DoctorArgs, env: &DoctorEnv) -> AiReport {
    resolve_ai_with_warnings(args, env).0
}

/// Like [`resolve_ai`], also returning configuration warnings.
pub fn resolve_ai_with_warnings(args: &DoctorArgs, env: &DoctorEnv) -> (AiReport, Vec<String>) {
    let mut warnings = Vec::new();
    let (provider_arg, provider_source, provider_warning) = resolve_provider(args, env);
    warnings.extend(provider_warning);
    let provider: Provider = provider_arg.into();
    let (model, model_source) = resolve_model(args, env, provider);
    let (base_url, base_url_source) = resolve_base_url(args, env, provider);
    let api_key = resolve_api_key(env, provider);
    let mut report = AiReport {
        provider: provider.as_str().to_string(),
        provider_source,
        model,
        model_source,
        base_url: redact_url(&base_url),
        base_url_source,
        api_key_present: api_key.is_some(),
        api_key_source: api_key_source(env, provider),
        checked: !args.offline,
        reachable: None,
        models: Vec::new(),
        error: None,
    };
    if !args.offline {
        let probe = probe_ai(
            provider,
            &base_url,
            api_key.as_deref(),
            Duration::from_secs(PROBE_TIMEOUT_SECS),
        );
        report.reachable = Some(probe.reachable);
        report.models = probe.models;
        report.error = probe.error;
    }
    (report, warnings)
}

/// Build the model listing URL for a provider base URL.
pub fn provider_models_url(provider: Provider, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match provider {
        Provider::Ollama => {
            let root = base.strip_suffix("/v1").unwrap_or(base);
            format!("{root}/api/tags")
        }
        Provider::OpenAi => format!("{base}/models"),
    }
}

/// Parse a provider model listing response.
pub fn parse_model_list(provider: Provider, body: &str) -> Result<Vec<String>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|error| format!("invalid JSON: {error}"))?;
    let array = match provider {
        Provider::Ollama => value
            .get("models")
            .and_then(Value::as_array)
            .ok_or_else(|| "missing 'models' array".to_string())?,
        Provider::OpenAi => value
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| value.get("models").and_then(Value::as_array))
            .ok_or_else(|| "missing 'data' array".to_string())?,
    };
    let keys: &[&str] = match provider {
        Provider::Ollama => &["name", "model"],
        Provider::OpenAi => &["id", "name", "model"],
    };
    let mut models = Vec::new();
    for item in array {
        let name = match item {
            Value::String(name) => Some(name.clone()),
            Value::Object(_) => keys
                .iter()
                .find_map(|key| item.get(*key).and_then(Value::as_str))
                .map(str::to_string),
            _ => None,
        };
        if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
            models.push(name);
        }
    }
    Ok(models)
}

/// Probe a provider's model listing endpoint.
///
/// This is the only function in the module that performs network I/O and is
/// never called when `--offline` is set. Errors are scrubbed of the API key.
pub fn probe_ai(
    provider: Provider,
    base_url: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> AiProbe {
    let url = provider_models_url(provider, base_url);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .build();
    let mut request = agent.get(&url).set("Accept", "application/json");
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    match request.call() {
        Ok(response) => match response.into_string() {
            Ok(body) => match parse_model_list(provider, &body) {
                Ok(models) => AiProbe {
                    reachable: true,
                    models,
                    error: None,
                },
                Err(message) => AiProbe {
                    reachable: true,
                    models: Vec::new(),
                    error: Some(sanitize_secret(
                        &format!(
                            "{} returned an unexpected response: {message}",
                            redact_url(&url)
                        ),
                        api_key,
                    )),
                },
            },
            Err(error) => AiProbe {
                reachable: true,
                models: Vec::new(),
                error: Some(sanitize_secret(
                    &format!("could not read response from {}: {error}", redact_url(&url)),
                    api_key,
                )),
            },
        },
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            let detail = truncate(&body.split_whitespace().collect::<Vec<_>>().join(" "), 200);
            let mut message = format!("HTTP {code} from {}", redact_url(&url));
            if !detail.is_empty() {
                message.push_str(": ");
                message.push_str(&detail);
            }
            AiProbe {
                reachable: false,
                models: Vec::new(),
                error: Some(sanitize_secret(&message, api_key)),
            }
        }
        Err(error) => AiProbe {
            reachable: false,
            models: Vec::new(),
            error: Some(sanitize_secret(
                &format!("request to {} failed: {error}", redact_url(&url)),
                api_key,
            )),
        },
    }
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        format!("{}...", value.chars().take(max_chars).collect::<String>())
    }
}

fn sanitize_secret(message: &str, secret: Option<&str>) -> String {
    match secret.map(str::trim).filter(|secret| !secret.is_empty()) {
        Some(secret) => message.replace(secret, "***"),
        None => message.to_string(),
    }
}

/// Redact URL userinfo and query values so credentials cannot leak.
pub fn redact_url(url: &str) -> String {
    let mut output = url.to_string();
    if let Some(scheme) = output.find("://") {
        let authority_start = scheme + 3;
        let authority_end = output[authority_start..]
            .find('/')
            .map(|index| authority_start + index)
            .unwrap_or(output.len());
        if let Some(at) = output[authority_start..authority_end].find('@') {
            let at = authority_start + at;
            output.replace_range(authority_start..at, "***");
        }
    }
    if let Some(query) = output.find('?') {
        let end = output[query..]
            .find('#')
            .map(|index| query + index)
            .unwrap_or(output.len());
        output.replace_range(query + 1..end, "<redacted>");
    }
    output
}

/// Detect all known external programs using `PATH` from the snapshot.
pub fn detect_binaries(env: &DoctorEnv) -> Vec<BinaryStatus> {
    KNOWN_BINARIES
        .iter()
        .map(|name| detect_binary_in(name, &env.path_dirs))
        .collect()
}

/// Detect one external program using the process `PATH`.
pub fn detect_binary(name: &str) -> BinaryStatus {
    let path_dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_default();
    detect_binary_in(name, &path_dirs)
}

/// Detect one external program using an explicit list of search directories.
/// Browser names also accept their common alternative executable names.
pub fn detect_binary_in(name: &str, path_dirs: &[PathBuf]) -> BinaryStatus {
    detect_binary_with(name, path_dirs, &browser_app_dirs())
}

/// Detect a program in PATH first, then in macOS application bundles.
///
/// Browsers installed as `.app` bundles on macOS live outside `PATH`, so
/// without the bundle fallback the doctor would report an installed Chrome or
/// Chromium as missing.
fn detect_binary_with(name: &str, path_dirs: &[PathBuf], app_dirs: &[PathBuf]) -> BinaryStatus {
    for candidate in binary_candidates(name) {
        if let Some(path) = find_executable(&candidate, path_dirs) {
            return binary_status(name, path);
        }
    }
    if let Some(path) = find_browser_app_bundle(name, app_dirs) {
        return binary_status(name, path);
    }
    BinaryStatus {
        name: name.to_string(),
        path: None,
        version: None,
    }
}

fn binary_status(name: &str, path: PathBuf) -> BinaryStatus {
    let version = probe_version(&path);
    BinaryStatus {
        name: name.to_string(),
        path: Some(path.display().to_string()),
        version,
    }
}

/// Directories holding macOS `.app` bundles.
fn browser_app_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/Applications")]
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Executable paths, relative to an application directory, for a browser name.
///
/// Mirrors the macOS fallbacks used by `web screenshot` for the browser names
/// the doctor tracks.
fn browser_app_bundles(name: &str) -> Vec<&'static str> {
    match name {
        "chromium" => vec!["Chromium.app/Contents/MacOS/Chromium"],
        "google-chrome" | "chrome" => vec![
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        ],
        _ => Vec::new(),
    }
}

fn find_browser_app_bundle(name: &str, app_dirs: &[PathBuf]) -> Option<PathBuf> {
    for bundle in browser_app_bundles(name) {
        for app_dir in app_dirs {
            let path = app_dir.join(bundle);
            if is_executable(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn binary_candidates(name: &str) -> Vec<String> {
    match name {
        "chromium" => vec!["chromium".to_string(), "chromium-browser".to_string()],
        "google-chrome" => vec![
            "google-chrome".to_string(),
            "google-chrome-stable".to_string(),
        ],
        other => vec![other.to_string()],
    }
}

/// Find an executable file by name in the given directories.
pub fn find_executable(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    let candidates = executable_names(name);
    for directory in path_dirs {
        for candidate in &candidates {
            let path = directory.join(candidate);
            if is_executable(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn executable_names(name: &str) -> Vec<String> {
    let mut names = vec![name.to_string()];
    if cfg!(windows) {
        for extension in ["exe", "cmd", "bat"] {
            let candidate = format!("{name}.{extension}");
            if !names
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&candidate))
            {
                names.push(candidate);
            }
        }
    }
    names
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

fn probe_version(path: &Path) -> Option<String> {
    for flag in ["--version", "-version", "-V", "version"] {
        let Ok(output) = Command::new(path).arg(flag).stdin(Stdio::null()).output() else {
            continue;
        };
        if output.status.success() || !output.stdout.is_empty() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stdout
                .lines()
                .chain(stderr.lines())
                .map(str::trim)
                .find(|line| !line.is_empty());
            if let Some(line) = line {
                return Some(truncate(line, 200));
            }
        }
    }
    None
}

/// Status for index files and the `.tbx` directory.
pub fn index_statuses(env: &DoctorEnv) -> Vec<IndexStatus> {
    let mut statuses: Vec<IndexStatus> = INDEX_PATHS
        .iter()
        .map(|relative| index_status(&env.cwd, relative))
        .collect();
    statuses.push(index_dir_status(&env.cwd, INDEX_DIR));
    statuses
}

/// Check one index file path relative to `cwd`.
pub fn index_status(cwd: &Path, relative: &str) -> IndexStatus {
    let path = cwd.join(relative);
    let display = display_path(cwd, &path);
    match fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => IndexStatus {
            path: display,
            kind: "file".to_string(),
            exists: false,
            size_bytes: None,
            sqlite: None,
            writable: None,
            status: "missing".to_string(),
            detail: None,
        },
        Err(error) => IndexStatus {
            path: display,
            kind: "file".to_string(),
            exists: false,
            size_bytes: None,
            sqlite: None,
            writable: None,
            status: "unreadable".to_string(),
            detail: Some(error.to_string()),
        },
        Ok(metadata) if metadata.is_dir() => IndexStatus {
            path: display,
            kind: "file".to_string(),
            exists: true,
            size_bytes: None,
            sqlite: None,
            writable: Some(probe_writable(&path)),
            status: "not-a-file".to_string(),
            detail: Some("expected a file".to_string()),
        },
        Ok(metadata) => {
            let writable = Some(file_writable(&path));
            match read_header(&path) {
                Ok(header) => {
                    let sqlite = header.starts_with(b"SQLite format 3\0");
                    IndexStatus {
                        path: display,
                        kind: "file".to_string(),
                        exists: true,
                        size_bytes: Some(metadata.len()),
                        sqlite: Some(sqlite),
                        writable,
                        status: if sqlite { "ok" } else { "not-sqlite" }.to_string(),
                        detail: if sqlite {
                            None
                        } else {
                            Some("file header is not SQLite format 3".to_string())
                        },
                    }
                }
                Err(error) => IndexStatus {
                    path: display,
                    kind: "file".to_string(),
                    exists: true,
                    size_bytes: Some(metadata.len()),
                    sqlite: None,
                    writable,
                    status: "unreadable".to_string(),
                    detail: Some(error.to_string()),
                },
            }
        }
    }
}

fn read_header(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut header = vec![0u8; 16];
    let mut filled = 0;
    while filled < header.len() {
        let read = file.read(&mut header[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    header.truncate(filled);
    Ok(header)
}

fn index_dir_status(cwd: &Path, relative: &str) -> IndexStatus {
    let path = cwd.join(relative);
    let display = display_path(cwd, &path);
    match fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => IndexStatus {
            path: display,
            kind: "directory".to_string(),
            exists: false,
            size_bytes: None,
            sqlite: None,
            writable: None,
            status: "missing".to_string(),
            detail: None,
        },
        Err(error) => IndexStatus {
            path: display,
            kind: "directory".to_string(),
            exists: false,
            size_bytes: None,
            sqlite: None,
            writable: None,
            status: "unreadable".to_string(),
            detail: Some(error.to_string()),
        },
        Ok(metadata) if !metadata.is_dir() => IndexStatus {
            path: display,
            kind: "directory".to_string(),
            exists: true,
            size_bytes: None,
            sqlite: None,
            writable: None,
            status: "not-a-directory".to_string(),
            detail: Some("expected a directory".to_string()),
        },
        Ok(_) => {
            let writable = probe_writable(&path);
            IndexStatus {
                path: display,
                kind: "directory".to_string(),
                exists: true,
                size_bytes: None,
                sqlite: None,
                writable: Some(writable),
                status: if writable { "ok" } else { "read-only" }.to_string(),
                detail: None,
            }
        }
    }
}

fn display_path(base: &Path, path: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.display().to_string(),
    }
}

fn file_writable(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).is_ok()
}

fn probe_writable(directory: &Path) -> bool {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe = directory.join(format!(".tbx-doctor-{}-{id}.tmp", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Parse POSIX `df -kP` output into `(filesystem, total_bytes, available_bytes)`.
pub fn parse_df_output(text: &str) -> Option<(String, u64, u64)> {
    for line in text.lines().rev() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let (Ok(total_blocks), Ok(available_blocks)) =
            (fields[1].parse::<u64>(), fields[3].parse::<u64>())
        else {
            continue;
        };
        return Some((
            fields[0].to_string(),
            total_blocks.saturating_mul(1024),
            available_blocks.saturating_mul(1024),
        ));
    }
    None
}

/// Best-effort free-space report for `path`.
pub fn disk_free(path: &Path) -> DiskStatus {
    let display = path.display().to_string();
    #[cfg(unix)]
    {
        match Command::new("df")
            .arg("-kP")
            .arg(path)
            .stdin(Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                match parse_df_output(&stdout) {
                    Some((filesystem, total_bytes, available_bytes)) => DiskStatus {
                        path: display,
                        filesystem: Some(filesystem),
                        total_bytes: Some(total_bytes),
                        available_bytes: Some(available_bytes),
                        error: None,
                    },
                    None => DiskStatus {
                        path: display,
                        filesystem: None,
                        total_bytes: None,
                        available_bytes: None,
                        error: Some("could not parse df output".to_string()),
                    },
                }
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let error = if stderr.is_empty() {
                    format!("df exited with {}", output.status)
                } else {
                    format!("df failed: {stderr}")
                };
                DiskStatus {
                    path: display,
                    filesystem: None,
                    total_bytes: None,
                    available_bytes: None,
                    error: Some(truncate(&error, 200)),
                }
            }
            Err(error) => DiskStatus {
                path: display,
                filesystem: None,
                total_bytes: None,
                available_bytes: None,
                error: Some(format!("df unavailable: {error}")),
            },
        }
    }
    #[cfg(not(unix))]
    {
        DiskStatus {
            path: display,
            filesystem: None,
            total_bytes: None,
            available_bytes: None,
            error: Some("disk free is not available on this platform".to_string()),
        }
    }
}

/// Render a report for humans. Secret values are never present in the report,
/// so only variable names can be printed.
pub fn render_human(report: &DoctorReport) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "tbx {} ({} {})",
        report.version, report.os, report.arch
    ));
    let cwd_note = match report.cwd_writable {
        Some(true) => " (writable)",
        Some(false) => " (not writable)",
        None => "",
    };
    lines.push(format!("cwd: {}{cwd_note}", report.cwd));
    if let Some(home) = &report.home {
        lines.push(format!("home: {home}"));
    }
    for disk in &report.disk {
        let space = match (disk.available_bytes, disk.total_bytes) {
            (Some(available), Some(total)) => {
                format!("{} free of {}", human_bytes(available), human_bytes(total))
            }
            _ => disk
                .error
                .clone()
                .unwrap_or_else(|| "unknown capacity".to_string()),
        };
        let filesystem = disk
            .filesystem
            .as_ref()
            .map(|filesystem| format!(" [{filesystem}]"))
            .unwrap_or_default();
        lines.push(format!("disk {}: {}{}", disk.path, space, filesystem));
    }

    let set_vars: Vec<String> = report
        .env
        .iter()
        .filter(|item| item.present)
        .map(|item| {
            if item.secret {
                format!("{} (secret, value hidden)", item.name)
            } else {
                item.name.clone()
            }
        })
        .collect();
    if set_vars.is_empty() {
        lines.push("config env: none detected".to_string());
    } else {
        lines.push(format!("config env: {}", set_vars.join(", ")));
    }

    let ai = &report.ai;
    let key_note = match (&ai.api_key_source, ai.api_key_present) {
        (Some(source), _) => format!("present ({source})"),
        (None, true) => "present".to_string(),
        (None, false) => "absent".to_string(),
    };
    lines.push(format!(
        "ai: provider {} ({}) model {} ({}) base-url {} ({}) api-key {}",
        ai.provider,
        ai.provider_source,
        ai.model,
        ai.model_source,
        ai.base_url,
        ai.base_url_source,
        key_note
    ));
    if !ai.checked {
        lines.push("ai network checks: skipped (--offline)".to_string());
    } else if let Some(reachable) = ai.reachable {
        if reachable {
            lines.push(format!("ai reachable: yes ({} models)", ai.models.len()));
        } else {
            lines.push("ai reachable: no".to_string());
        }
    }
    if !ai.models.is_empty() {
        lines.push(format!("ai models: {}", ai.models.join(", ")));
    }
    if let Some(error) = &ai.error {
        lines.push(format!("ai error: {error}"));
    }

    lines.push("external tools:".to_string());
    let width = report
        .binaries
        .iter()
        .map(|binary| binary.name.len())
        .max()
        .unwrap_or(0);
    for binary in &report.binaries {
        match (&binary.path, &binary.version) {
            (Some(path), Some(version)) => {
                lines.push(format!("  {:<width$}  {} ({})", binary.name, path, version));
            }
            (Some(path), None) => {
                lines.push(format!("  {:<width$}  {}", binary.name, path));
            }
            (None, _) => {
                lines.push(format!("  {:<width$}  not found", binary.name));
            }
        }
    }

    lines.push("indexes:".to_string());
    for index in &report.indexes {
        let mut details: Vec<String> = Vec::new();
        if let Some(size) = index.size_bytes {
            details.push(human_bytes(size));
        }
        if let Some(sqlite) = index.sqlite {
            details.push(if sqlite { "sqlite" } else { "not sqlite" }.to_string());
        }
        if let Some(writable) = index.writable {
            details.push(if writable { "writable" } else { "read-only" }.to_string());
        }
        if let Some(detail) = &index.detail {
            details.push(detail.clone());
        }
        let suffix = if details.is_empty() {
            String::new()
        } else {
            format!(" ({})", details.join(", "))
        };
        lines.push(format!("  {}  {}{}", index.path, index.status, suffix));
    }

    if !report.warnings.is_empty() {
        lines.push("warnings:".to_string());
        for warning in &report.warnings {
            lines.push(format!("  - {warning}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::tmpdir;
    use std::collections::BTreeMap;

    fn test_env(cwd: &Path, vars: &[(&str, &str)]) -> DoctorEnv {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        DoctorEnv::new(cwd.to_path_buf(), Vec::new(), None, vars)
    }

    #[test]
    fn offline_report_is_serializable_and_masks_secrets() {
        let dir = tmpdir("doctor-offline");
        fs::write(dir.join(".tbx-search.db"), b"SQLite format 3\0some payload").unwrap();
        fs::create_dir_all(dir.join(".tbx")).unwrap();
        let env = test_env(
            &dir,
            &[
                ("TBX_AI_PROVIDER", "ollama"),
                ("TBX_AI_MODEL", "llava-test"),
                ("TBX_AI_API_KEY", "super-secret-token"),
                ("TBX_CUSTOM_SETTING", "hidden-value"),
            ],
        );
        let report = collect_report(&DoctorArgs::offline(), &env);
        assert!(report.offline);
        assert_eq!(report.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(report.os, std::env::consts::OS);
        assert_eq!(report.arch, std::env::consts::ARCH);
        assert_eq!(report.ai.provider, "ollama");
        assert_eq!(report.ai.provider_source, "env:TBX_AI_PROVIDER");
        assert_eq!(report.ai.model, "llava-test");
        assert_eq!(report.ai.model_source, "env:TBX_AI_MODEL");
        assert!(report.ai.api_key_present);
        assert_eq!(
            report.ai.api_key_source.as_deref(),
            Some("env:TBX_AI_API_KEY")
        );
        assert!(!report.ai.checked);
        assert_eq!(report.ai.reachable, None);
        assert!(report.ai.models.is_empty());
        assert_eq!(report.cwd_writable, Some(true));

        let search = report
            .indexes
            .iter()
            .find(|index| index.path == ".tbx-search.db")
            .expect("search index entry");
        assert_eq!(search.kind, "file");
        assert!(search.exists);
        assert_eq!(search.sqlite, Some(true));
        assert_eq!(search.status, "ok");
        let ai_index = report
            .indexes
            .iter()
            .find(|index| index.path == ".tbx/ai.sqlite")
            .expect("ai index entry");
        assert!(!ai_index.exists);
        assert_eq!(ai_index.status, "missing");
        let state_dir = report
            .indexes
            .iter()
            .find(|index| index.path == ".tbx")
            .expect("state dir entry");
        assert_eq!(state_dir.kind, "directory");
        assert_eq!(state_dir.status, "ok");

        let json = report.to_json();
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(json["offline"], true);
        assert_eq!(json["ai"]["checked"], false);
        assert_eq!(json["ai"]["reachable"], Value::Null);
        let text = serde_json::to_string(&json).unwrap();
        assert!(!text.contains("super-secret-token"));
        assert!(!text.contains("hidden-value"));
        assert!(text.contains("TBX_CUSTOM_SETTING"));
        let secret = json["env"]["vars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "TBX_AI_API_KEY")
            .unwrap();
        assert_eq!(secret["present"], true);
        assert_eq!(secret["secret"], true);
        let custom = json["env"]["vars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "TBX_CUSTOM_SETTING")
            .unwrap();
        assert_eq!(custom["present"], true);
        assert_eq!(custom["secret"], false);
        assert_eq!(report.binaries.len(), KNOWN_BINARIES.len());
        assert_eq!(report.indexes.len(), INDEX_PATHS.len() + 1);
    }

    #[test]
    fn config_provenance_and_masking() {
        let dir = tmpdir("doctor-config");
        let env = test_env(
            &dir,
            &[
                ("TBX_AI_PROVIDER", "openai"),
                ("OPENAI_MODEL", "env-model"),
                ("OPENAI_BASE_URL", "https://api.example.invalid/v1/"),
                ("OPENAI_API_KEY", "sk-secret-12345"),
                ("OLLAMA_HOST", "http://ignored-host:11434"),
            ],
        );
        let args = DoctorArgs {
            offline: true,
            provider: None,
            model: None,
            base_url: None,
        };
        let report = collect_report(&args, &env);
        assert_eq!(report.ai.provider, "openai");
        assert_eq!(report.ai.provider_source, "env:TBX_AI_PROVIDER");
        assert_eq!(report.ai.model, "env-model");
        assert_eq!(report.ai.model_source, "env:OPENAI_MODEL");
        assert_eq!(report.ai.base_url, "https://api.example.invalid/v1");
        assert_eq!(report.ai.base_url_source, "env:OPENAI_BASE_URL");
        assert!(report.ai.api_key_present);
        assert_eq!(
            report.ai.api_key_source.as_deref(),
            Some("env:OPENAI_API_KEY")
        );
        let text = serde_json::to_string(&report.to_json()).unwrap();
        assert!(!text.contains("sk-secret-12345"));
        assert!(!text.contains("ignored-host"));
        let human = render_human(&report);
        assert!(human.contains("OPENAI_API_KEY (secret, value hidden)"));
        assert!(!human.contains("sk-secret-12345"));

        // Explicit flags win over every environment variable.
        let args = DoctorArgs {
            offline: true,
            provider: Some(ProviderArg::Ollama),
            model: Some("flag-model".to_string()),
            base_url: Some("http://flag-host:1234/v1".to_string()),
        };
        let report = collect_report(&args, &env);
        assert_eq!(report.ai.provider, "ollama");
        assert_eq!(report.ai.provider_source, "flag");
        assert_eq!(report.ai.model, "flag-model");
        assert_eq!(report.ai.model_source, "flag");
        assert_eq!(report.ai.base_url, "http://flag-host:1234/v1");
        assert_eq!(report.ai.base_url_source, "flag");
        // OPENAI_API_KEY does not configure the Ollama provider.
        assert!(!report.ai.api_key_present);
        assert_eq!(report.ai.api_key_source, None);

        let vars = env_statuses(&env.vars);
        assert!(vars
            .iter()
            .any(|item| item.name == "OPENAI_API_KEY" && item.present && item.secret));
        assert!(vars
            .iter()
            .any(|item| item.name == "OPENAI_MODEL" && item.present && !item.secret));
        assert!(vars
            .iter()
            .any(|item| item.name == "TBX_WHISPER_MODEL" && !item.present));
        assert!(env_is_secret("OPENAI_API_KEY"));
        assert!(env_is_secret("TBX_AI_API_KEY"));
        assert!(!env_is_secret("OLLAMA_HOST"));
    }

    #[test]
    fn invalid_provider_environment_is_reported_as_warning() {
        let dir = tmpdir("doctor-provider");
        let env = test_env(
            &dir,
            &[
                ("TBX_AI_PROVIDER", "definitely-not-a-provider"),
                ("TBX_AI_API_KEY", "secret-value"),
            ],
        );
        let report = collect_report(&DoctorArgs::offline(), &env);
        assert_eq!(report.ai.provider, "ollama");
        assert_eq!(report.ai.provider_source, "default");
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("TBX_AI_PROVIDER"));
        assert!(!report.warnings[0].contains("definitely-not-a-provider"));
        let text = serde_json::to_string(&report.to_json()).unwrap();
        assert!(!text.contains("secret-value"));
    }

    #[test]
    fn model_list_parsing_and_endpoint_urls() {
        assert_eq!(
            provider_models_url(Provider::Ollama, "http://localhost:11434/"),
            "http://localhost:11434/api/tags"
        );
        assert_eq!(
            provider_models_url(Provider::Ollama, "http://localhost:11434/v1"),
            "http://localhost:11434/api/tags"
        );
        assert_eq!(
            provider_models_url(Provider::OpenAi, "https://api.openai.com/v1/"),
            "https://api.openai.com/v1/models"
        );

        let models = parse_model_list(
            Provider::Ollama,
            r#"{"models":[{"name":"llava:latest"},{"model":"qwen3"},{"name":""}]}"#,
        )
        .unwrap();
        assert_eq!(models, vec!["llava:latest", "qwen3"]);
        let models = parse_model_list(
            Provider::OpenAi,
            r#"{"data":[{"id":"gpt-4o-mini"},{"id":"deepseek-r1"}]}"#,
        )
        .unwrap();
        assert_eq!(models, vec!["gpt-4o-mini", "deepseek-r1"]);
        assert!(parse_model_list(Provider::Ollama, "{}").is_err());
        assert!(parse_model_list(Provider::OpenAi, "not json").is_err());
        assert!(parse_model_list(Provider::OpenAi, r#"{"data":[]}"#)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn disk_capacity_output_is_parsed() {
        let text = "Filesystem   1024-blocks      Used Available Capacity  Mounted on\n\
                    /dev/disk3s5   971298980  88303192 857182508    10%    /System/Volumes/Data\n";
        let (filesystem, total, available) = parse_df_output(text).expect("parsed df output");
        assert_eq!(filesystem, "/dev/disk3s5");
        assert_eq!(total, 971_298_980u64 * 1024);
        assert_eq!(available, 857_182_508u64 * 1024);
        assert!(parse_df_output("not df output").is_none());
    }

    #[test]
    fn redact_url_masks_credentials() {
        assert_eq!(
            redact_url("https://user:pass@example.com/v1"),
            "https://***@example.com/v1"
        );
        assert_eq!(
            redact_url("https://example.com/v1?api_key=abc#frag"),
            "https://example.com/v1?<redacted>#frag"
        );
        assert_eq!(
            redact_url("http://localhost:11434"),
            "http://localhost:11434"
        );
    }

    #[cfg(unix)]
    #[test]
    fn binary_lookup_uses_fake_temp_executable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tmpdir("doctor-binary");
        let bin_dir = dir.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let fake = bin_dir.join("tbx-fake-tool");
        fs::write(&fake, "#!/bin/sh\necho 'tbx-fake-tool 1.2.3'\n").unwrap();
        let mut permissions = fs::metadata(&fake).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake, permissions).unwrap();

        let status = detect_binary_in("tbx-fake-tool", std::slice::from_ref(&bin_dir));
        assert_eq!(status.name, "tbx-fake-tool");
        assert!(status.found());
        assert!(status.path.as_deref().unwrap().ends_with("tbx-fake-tool"));
        assert_eq!(status.version.as_deref(), Some("tbx-fake-tool 1.2.3"));

        let missing = detect_binary_in("tbx-missing-tool", std::slice::from_ref(&bin_dir));
        assert!(!missing.found());
        assert_eq!(missing.path, None);
        assert_eq!(missing.version, None);

        // Non-executable files on PATH are ignored.
        let not_executable = bin_dir.join("tbx-not-executable");
        fs::write(&not_executable, "#!/bin/sh\necho nope\n").unwrap();
        let ignored = detect_binary_in("tbx-not-executable", std::slice::from_ref(&bin_dir));
        assert!(!ignored.found());

        // Browser lookups accept their alternative executable names.
        let alias = bin_dir.join("chromium-browser");
        fs::write(&alias, "#!/bin/sh\necho 'Chromium 120.0'\n").unwrap();
        let mut permissions = fs::metadata(&alias).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&alias, permissions).unwrap();
        let chromium = detect_binary_in("chromium", &[bin_dir]);
        assert_eq!(chromium.name, "chromium");
        assert!(chromium
            .path
            .as_deref()
            .unwrap()
            .ends_with("chromium-browser"));
        assert_eq!(chromium.version.as_deref(), Some("Chromium 120.0"));
    }

    #[cfg(unix)]
    #[test]
    fn browser_lookup_falls_back_to_macos_app_bundles() {
        use std::os::unix::fs::PermissionsExt;

        fn install(path: &Path, output: &str) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("#!/bin/sh\necho '{output}'\n")).unwrap();
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(path, permissions).unwrap();
        }

        let dir = tmpdir("doctor-app-bundle");
        let apps = dir.join("Applications");
        let chrome = apps.join("Google Chrome.app/Contents/MacOS/Google Chrome");
        install(&chrome, "Google Chrome 131.0");

        let status = detect_binary_with("google-chrome", &[], std::slice::from_ref(&apps));
        assert!(status.found());
        assert_eq!(status.path, Some(chrome.display().to_string()));
        assert_eq!(status.version.as_deref(), Some("Google Chrome 131.0"));

        // Both tracked Chrome names resolve to the same application bundle.
        assert!(detect_binary_with("chrome", &[], std::slice::from_ref(&apps)).found());
        // A different browser name must not claim the Chrome bundle.
        assert!(!detect_binary_with("chromium", &[], std::slice::from_ref(&apps)).found());
        // Non-browser tools never consult application bundles.
        assert!(!detect_binary_with("ffmpeg", &[], std::slice::from_ref(&apps)).found());

        // A PATH match takes precedence over an application bundle.
        let bin_dir = dir.join("bin");
        let on_path = bin_dir.join("chrome");
        install(&on_path, "Chrome on PATH");
        let status = detect_binary_with("chrome", &[bin_dir], std::slice::from_ref(&apps));
        assert_eq!(status.path, Some(on_path.display().to_string()));
        assert_eq!(status.version.as_deref(), Some("Chrome on PATH"));
    }
}
