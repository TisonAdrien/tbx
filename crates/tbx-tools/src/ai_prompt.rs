//! Generic prompt and chat tools backed by the configured AI provider.
//!
//! Examples:
//!
//! ```text
//! tbx ai prompt "Summarize this file" -f notes.md --schema resume.json
//! tbx ai prompt --template review.md --role "You are a careful code reviewer." -f src/lib.rs
//! cat notes.md | tbx ai prompt "Extract action items"
//! tbx ai chat --session work --files design.md
//! tbx ai chat --continue
//! ```

use crate::ai::{is_local_url, AiOptions};
use anyhow::{anyhow, bail, Context as _, Result};
use clap::Args;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tbx_ai_core::{AiClient, AiConfig, ChatRequest, Provider};
use tbx_core::{json_error, json_ok, Context as TbxContext, Tool};

/// Default SQLite cache database for `tbx ai prompt`.
pub const DEFAULT_CACHE_DB: &str = ".tbx/ai-cache.sqlite";
/// Default SQLite transcript for `tbx ai chat`.
pub const DEFAULT_CHAT_LOG: &str = ".tbx/ai.sqlite";
/// Character budget used when including prior chat messages in a request.
pub const CHAT_HISTORY_CHAR_BUDGET: usize = 24_000;

const CACHE_KEY_VERSION: u32 = 1;

/// Clap `long_about` text for the `tbx ai prompt` subcommand.
pub const AI_PROMPT_LONG_ABOUT: &str =
    "Send one prompt to the configured AI provider and print the response.\n\n\
Examples:\n  \
tbx ai prompt 'Summarize this file' -f notes.md --schema resume.json --provider ollama\n  \
tbx ai prompt --role 'You are a careful code reviewer.' -f src/lib.rs 'Review this file'\n  \
tbx ai prompt --template review.md -f src/lib.rs\n  \
cat notes.md | tbx ai prompt 'Extract action items'\n  \
tbx ai prompt --print-request --json 'Audit the request'\n\n\
Files are read as UTF-8 (BOM stripped) and included with their path labels. \
When stdin is piped it is appended to the prompt (or used as the prompt when no \
positional prompt is given). --schema validates the model output as JSON and \
enables JSON mode. Responses are cached by default in .tbx/ai-cache.sqlite; use \
--no-cache to bypass the cache. The response is printed to stdout; --json emits \
one JSONL envelope.";
/// Clap `long_about` text for the `tbx ai chat` subcommand.
pub const AI_CHAT_LONG_ABOUT: &str =
    "Chat with an AI provider using a resumable SQLite transcript.\n\n\
Examples:\n  \
tbx ai chat --files design.md 'Summarize the design'\n  \
tbx ai chat --session work\n  \
tbx ai chat --continue --json\n  \
tbx ai chat --continue --max-turns 1 --print-request\n\n\
Conversation state is stored in .tbx/ai.sqlite (override with --log). \
--continue resumes the most recently updated session; --session ID resumes or \
creates that id. Piped stdin is sent as one complete message; an interactive \
terminal reads one message per line until EOF, /quit, or /exit. --files are \
attached to the first turn. Prior messages are included within a 24000-character \
budget. --json emits one JSONL line per assistant response.";
/// Prompt arguments for `tbx ai prompt`.
#[derive(Args, Debug, Clone)]
pub struct AiPromptArgs {
    /// Prompt text. When omitted, input is read from stdin or --file.
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,

    /// Include a UTF-8 text file as labeled context (repeatable)
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    pub files: Vec<PathBuf>,

    /// Role instructions prepended to the system prompt
    #[arg(long, value_name = "TEXT")]
    pub role: Option<String>,

    /// System instructions sent to the provider
    #[arg(long, value_name = "TEXT")]
    pub system: Option<String>,

    /// JSON schema (a file path, or inline JSON starting with `{`) for the response
    #[arg(long, value_name = "SCHEMA")]
    pub schema: Option<String>,

    /// Prompt template file containing {{input}}, {{files}}, and {{prompt}} placeholders
    #[arg(long, value_name = "PATH")]
    pub template: Option<PathBuf>,

    /// Cache successful responses in SQLite (the default)
    #[arg(long, conflicts_with = "no_cache")]
    pub cache: bool,

    /// Disable the response cache
    #[arg(long)]
    pub no_cache: bool,

    /// SQLite cache database path
    #[arg(long, value_name = "PATH", default_value = DEFAULT_CACHE_DB)]
    pub cache_db: PathBuf,

    /// Print the request that would be sent, without calling the provider
    #[arg(long)]
    pub print_request: bool,

    #[command(flatten)]
    pub ai: AiOptions,
}

/// Prompt tool implementation.
#[derive(Debug, Clone)]
pub struct AiPromptTool {
    pub args: AiPromptArgs,
}

impl Tool for AiPromptTool {
    fn name(&self) -> &'static str {
        "ai prompt"
    }

    fn description(&self) -> &'static str {
        "Send one prompt to an AI provider, with files, templates, schema validation, and caching"
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        let result = read_stdin_if_piped()
            .and_then(|stdin| execute_prompt(&self.args, ctx, stdin.as_deref()).map(|_| ()));
        if let Err(error) = &result {
            if ctx.json {
                let detail = format!("{error:#}");
                json_error(&json!({"status": "error", "error": detail}), &detail);
            }
        }
        result
    }
}

/// Chat arguments for `tbx ai chat`.
#[derive(Args, Debug, Clone)]
pub struct AiChatArgs {
    /// Session id to resume or create
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,

    /// Resume the most recently updated session
    #[arg(long = "continue", conflicts_with = "session")]
    pub continue_latest: bool,

    /// Include text files as labeled context in the first turn (repeatable)
    #[arg(long = "files", alias = "file", value_name = "PATH")]
    pub files: Vec<PathBuf>,

    /// SQLite conversation log path
    #[arg(long, value_name = "PATH", default_value = DEFAULT_CHAT_LOG)]
    pub log: PathBuf,

    /// System instructions sent on every turn
    #[arg(long, value_name = "TEXT")]
    pub system: Option<String>,

    /// Maximum number of interactive turns
    #[arg(long, value_name = "N")]
    pub max_turns: Option<usize>,

    /// Print the request that would be sent, without calling the provider
    #[arg(long)]
    pub print_request: bool,

    #[command(flatten)]
    pub ai: AiOptions,
}

/// Chat tool implementation.
#[derive(Debug, Clone)]
pub struct AiChatTool {
    pub args: AiChatArgs,
}

impl Tool for AiChatTool {
    fn name(&self) -> &'static str {
        "ai chat"
    }

    fn description(&self) -> &'static str {
        "Chat with an AI provider and keep a resumable SQLite transcript"
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        run_chat(&self.args, ctx)
    }
}

/// One text file included as labeled prompt context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptFile {
    /// Path as provided by the user.
    pub path: PathBuf,
    /// UTF-8 contents with a leading BOM removed.
    pub content: String,
    /// Raw file size in bytes (including any BOM).
    pub bytes: u64,
    /// BLAKE3 hash of the raw file bytes.
    pub blake3: String,
}

/// Read UTF-8 text files, strip a leading BOM, and hash their raw bytes.
pub fn load_prompt_files(paths: &[PathBuf]) -> Result<Vec<PromptFile>> {
    paths
        .iter()
        .map(|path| {
            let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
            let size = bytes.len() as u64;
            let hash = blake3::hash(&bytes).to_hex().to_string();
            let text = String::from_utf8(bytes)
                .map_err(|_| anyhow!("{} is not valid UTF-8", path.display()))?;
            Ok(PromptFile {
                path: path.clone(),
                content: strip_bom(&text).to_string(),
                bytes: size,
                blake3: hash,
            })
        })
        .collect()
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn read_text_file(path: &Path, label: &str) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {label} {}", path.display()))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow!("{label} {} is not valid UTF-8", path.display()))?;
    Ok(strip_bom(&text).to_string())
}

fn render_files(files: &[PromptFile]) -> String {
    let blocks: Vec<String> = files
        .iter()
        .map(|file| {
            let path = file.path.display();
            format!(
                "--- file: {path} ---\n{}\n--- end file: {path} ---",
                file.content.trim_end_matches('\n')
            )
        })
        .collect();
    blocks.join("\n\n")
}

fn file_metadata(file: &PromptFile) -> Value {
    json!({
        "path": file.path.display().to_string(),
        "bytes": file.bytes,
        "blake3": file.blake3,
    })
}

/// Combine the positional prompt and piped stdin into the user input text.
pub fn compose_input(prompt: Option<&str>, stdin: Option<&str>) -> String {
    let prompt = prompt.filter(|text| !text.trim().is_empty());
    let stdin = stdin
        .map(strip_bom)
        .filter(|text| !text.trim().is_empty())
        .map(|text| text.trim_end().to_string());
    match (prompt, stdin) {
        (Some(prompt), Some(stdin)) => {
            format!("{}\n\n--- stdin ---\n{}", prompt.trim_end(), stdin)
        }
        (Some(prompt), None) => prompt.trim_end().to_string(),
        (None, Some(stdin)) => stdin,
        (None, None) => String::new(),
    }
}

/// Join the user input and the labeled file block.
pub fn compose_prompt(input: &str, files_block: &str) -> String {
    match (input.is_empty(), files_block.is_empty()) {
        (true, true) => String::new(),
        (true, false) => files_block.to_string(),
        (false, true) => input.to_string(),
        (false, false) => format!("{input}\n\n{files_block}"),
    }
}

/// Expand `{{input}}`, `{{files}}`, and `{{prompt}}` placeholders in one pass.
///
/// Replacement text is never scanned again, so a prompt that itself contains a
/// placeholder-looking string cannot trigger a second substitution.
pub fn expand_template(template: &str, input: &str, files_block: &str, prompt: &str) -> String {
    let mut output = String::with_capacity(template.len() + input.len());
    let mut rest = template;
    while let Some(position) = rest.find("{{") {
        output.push_str(&rest[..position]);
        let tail = &rest[position..];
        if let Some(remaining) = tail.strip_prefix("{{input}}") {
            output.push_str(input);
            rest = remaining;
        } else if let Some(remaining) = tail.strip_prefix("{{files}}") {
            output.push_str(files_block);
            rest = remaining;
        } else if let Some(remaining) = tail.strip_prefix("{{prompt}}") {
            output.push_str(prompt);
            rest = remaining;
        } else {
            // Not a known placeholder: keep the '{' and continue the scan from the
            // next character so overlapping markers are still found.
            output.push('{');
            rest = &tail[1..];
        }
    }
    output.push_str(rest);
    output
}

fn build_system_prompt(
    role: Option<&str>,
    system: Option<&str>,
    schema: Option<&Value>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(role) = role.map(str::trim).filter(|text| !text.is_empty()) {
        parts.push(role.to_string());
    }
    if let Some(system) = system.map(str::trim).filter(|text| !text.is_empty()) {
        parts.push(system.to_string());
    }
    if let Some(schema) = schema {
        let rendered = serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
        parts.push(format!(
            "Respond with a single JSON value that conforms to the following JSON schema. \
             Return only the JSON value, without markdown fences or commentary.\n\n{rendered}"
        ));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Load a JSON schema from a file path or an inline object string.
pub fn load_schema(spec: &str) -> Result<Value> {
    let trimmed = spec.trim();
    let (text, source) = if trimmed.starts_with('{') {
        (trimmed.to_string(), "inline schema".to_string())
    } else {
        let path = Path::new(trimmed);
        (
            read_text_file(path, "schema")?,
            format!("schema {}", path.display()),
        )
    };
    let schema: Value =
        serde_json::from_str(&text).with_context(|| format!("parse JSON {source}"))?;
    if !schema.is_object() {
        bail!("{source} must be a JSON object");
    }
    Ok(schema)
}

/// Validate a model response as JSON against a schema's type, required,
/// properties, and items keywords. Extra properties are allowed.
pub fn validate_json_output(schema: &Value, output: &str) -> Result<Value> {
    let value: Value = serde_json::from_str(output.trim())
        .map_err(|error| anyhow!("model response is not valid JSON: {error}"))?;
    validate_schema_value(schema, &value, "$")?;
    Ok(value)
}

fn validate_schema_value(schema: &Value, value: &Value, path: &str) -> Result<()> {
    if let Some(expected) = schema.get("type") {
        let types: Vec<&str> = match expected {
            Value::String(name) => vec![name.as_str()],
            Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
            _ => bail!("schema at {path} has an invalid 'type' keyword"),
        };
        if !types.is_empty() && !types.iter().any(|name| json_type_matches(name, value)) {
            bail!(
                "value at {path} has type {}, expected {}",
                json_type_name(value),
                types.join(" or ")
            );
        }
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for name in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(name) {
                    bail!("value at {path} is missing required property '{name}'");
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, subschema) in properties {
                if let Some(property) = object.get(name) {
                    validate_schema_value(subschema, property, &format!("{path}.{name}"))?;
                }
            }
        }
    }
    if let Some(array) = value.as_array() {
        if let Some(items) = schema.get("items") {
            for (index, item) in array.iter().enumerate() {
                validate_schema_value(items, item, &format!("{path}[{index}]"))?;
            }
        }
    }
    Ok(())
}

fn json_type_matches(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value
                    .as_f64()
                    .map(|number| number.fract() == 0.0)
                    .unwrap_or(false)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Debug, Clone)]
struct PreparedPrompt {
    prompt: String,
    system: Option<String>,
    files: Vec<PromptFile>,
    schema: Option<Value>,
}

fn prepare_prompt(args: &AiPromptArgs, stdin: Option<&str>) -> Result<PreparedPrompt> {
    let files = load_prompt_files(&args.files)?;
    let schema = match args.schema.as_deref() {
        Some(spec) => Some(load_schema(spec)?),
        None => None,
    };
    let template = match &args.template {
        Some(path) => Some(read_text_file(path, "template")?),
        None => None,
    };

    let input = compose_input(args.prompt.as_deref(), stdin);
    let files_block = render_files(&files);
    let base_prompt = compose_prompt(&input, &files_block);
    let prompt = match &template {
        Some(template) => expand_template(template, &input, &files_block, &base_prompt),
        None => base_prompt,
    };
    if prompt.trim().is_empty() {
        if let Some(template) = &args.template {
            bail!(
                "prompt template {} did not produce any text",
                template.display()
            );
        }
        bail!("no prompt provided; pass a prompt argument, --file PATH, or pipe text on stdin");
    }
    let system = build_system_prompt(
        args.role.as_deref(),
        args.system.as_deref(),
        schema.as_ref(),
    );
    Ok(PreparedPrompt {
        prompt,
        system,
        files,
        schema,
    })
}

/// Inputs that determine the prompt cache key.
#[derive(Debug, Clone)]
pub struct PromptFingerprint {
    pub provider: String,
    pub model: String,
    pub system: Option<String>,
    pub prompt: String,
    pub files: Vec<PromptFile>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub json_mode: bool,
    pub schema: Option<Value>,
}

/// Hash the provider, model, prompt, file hashes, generation settings, and schema.
///
/// The provider base URL and API key are deliberately excluded.
pub fn cache_key(fingerprint: &PromptFingerprint) -> String {
    let files: Vec<Value> = fingerprint.files.iter().map(file_metadata).collect();
    let material = json!({
        "version": CACHE_KEY_VERSION,
        "provider": fingerprint.provider,
        "model": fingerprint.model,
        "system": fingerprint.system,
        "prompt": fingerprint.prompt,
        "files": files,
        "temperature_bits": fingerprint.temperature.map(f32::to_bits),
        "max_tokens": fingerprint.max_tokens,
        "json_mode": fingerprint.json_mode,
        "schema": fingerprint.schema,
    });
    let bytes = serde_json::to_vec(&material).expect("cache key material is JSON-serializable");
    blake3::hash(&bytes).to_hex().to_string()
}

#[derive(Debug, Clone)]
struct CachedPrompt {
    response: String,
}

/// Open (creating if needed) the SQLite prompt cache.
pub fn open_cache_db(path: &Path) -> Result<Connection> {
    create_parent_dir(path)?;
    let connection = Connection::open(path)
        .with_context(|| format!("open cache database {}", path.display()))?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS ai_cache (
                 cache_key TEXT PRIMARY KEY,
                 provider TEXT NOT NULL,
                 model TEXT NOT NULL,
                 prompt TEXT NOT NULL,
                 system TEXT,
                 files TEXT,
                 schema TEXT,
                 response TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )
        .with_context(|| format!("initialize cache database {}", path.display()))?;
    Ok(connection)
}

fn create_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create directory {}", parent.display()))?;
        }
    }
    Ok(())
}

fn cache_lookup(connection: &Connection, key: &str) -> Result<Option<CachedPrompt>> {
    connection
        .query_row(
            "SELECT response FROM ai_cache WHERE cache_key = ?1",
            params![key],
            |row| {
                Ok(CachedPrompt {
                    response: row.get(0)?,
                })
            },
        )
        .optional()
        .context("read prompt cache")
}

fn cache_store(
    connection: &Connection,
    key: &str,
    fingerprint: &PromptFingerprint,
    response: &str,
    created_at: i64,
) -> Result<()> {
    let files = serde_json::to_string(
        &fingerprint
            .files
            .iter()
            .map(file_metadata)
            .collect::<Vec<_>>(),
    )
    .context("encode cached file metadata")?;
    let schema = match &fingerprint.schema {
        Some(schema) => Some(serde_json::to_string(schema).context("encode cached schema")?),
        None => None,
    };
    connection
        .execute(
            "INSERT INTO ai_cache (cache_key, provider, model, prompt, system, files, schema, response, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(cache_key) DO UPDATE SET \
                 response = excluded.response, created_at = excluded.created_at",
            params![
                key,
                fingerprint.provider,
                fingerprint.model,
                fingerprint.prompt,
                fingerprint.system,
                files,
                schema,
                response,
                created_at
            ],
        )
        .context("write prompt cache")?;
    Ok(())
}

fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn chat_endpoint(config: &AiConfig) -> String {
    let path = match config.provider {
        Provider::Ollama => "api/chat",
        Provider::OpenAi => "chat/completions",
    };
    format!("{}/{}", config.base_url.trim_end_matches('/'), path)
}

fn mode_for(base_url: &str) -> &'static str {
    if is_local_url(base_url) {
        "local"
    } else {
        "hosted"
    }
}

fn request_audit_json(
    config: &AiConfig,
    request: &ChatRequest,
    files: &[PromptFile],
    schema: Option<&Value>,
    cache: Option<Value>,
) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    messages.push(json!({"role": "user", "content": request.prompt}));
    let mut audit = json!({
        "status": "request",
        "provider": config.provider.as_str(),
        "model": config.model,
        "base_url": config.base_url,
        "endpoint": chat_endpoint(config),
        "mode": mode_for(&config.base_url),
        "key_present": config.api_key.is_some(),
        "messages": messages,
        "files": files.iter().map(file_metadata).collect::<Vec<_>>(),
        "json": request.json_mode,
        "schema": schema,
        "temperature": request.temperature,
        "max_tokens": request.max_tokens,
    });
    if let Some(cache) = cache {
        audit["cache"] = cache;
    }
    audit
}

fn print_request_audit(audit: &Value) {
    println!("provider: {}", audit["provider"].as_str().unwrap_or(""));
    println!("endpoint: {}", audit["endpoint"].as_str().unwrap_or(""));
    println!("model: {}", audit["model"].as_str().unwrap_or(""));
    println!("mode: {}", audit["mode"].as_str().unwrap_or(""));
    println!(
        "api_key: {}",
        if audit["key_present"].as_bool().unwrap_or(false) {
            "present (value redacted)"
        } else {
            "absent"
        }
    );
    if let Some(session) = audit.get("session").and_then(Value::as_str) {
        println!("session: {session}");
    }
    println!("json: {}", audit["json"]);
    if !audit["temperature"].is_null() {
        println!("temperature: {}", audit["temperature"]);
    }
    if !audit["max_tokens"].is_null() {
        println!("max_tokens: {}", audit["max_tokens"]);
    }
    if let Some(messages) = audit["messages"].as_array() {
        println!("messages:");
        for message in messages {
            let role = message["role"].as_str().unwrap_or("user");
            let content = message["content"].as_str().unwrap_or("");
            println!("  [{role}]");
            if content.is_empty() {
                println!("    (empty)");
            } else {
                for line in content.lines() {
                    println!("    {line}");
                }
            }
        }
    }
    match audit["files"].as_array() {
        Some(files) if !files.is_empty() => {
            println!("files:");
            for file in files {
                println!(
                    "  - {} ({} bytes, blake3 {})",
                    file["path"].as_str().unwrap_or(""),
                    file["bytes"],
                    file["blake3"].as_str().unwrap_or("")
                );
            }
        }
        _ => println!("files: none"),
    }
    if let Some(schema) = audit.get("schema").filter(|value| !value.is_null()) {
        println!("schema:");
        let rendered = serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
        for line in rendered.lines() {
            println!("  {line}");
        }
    }
    if let Some(cache) = audit.get("cache") {
        println!(
            "cache: enabled={} key={} db={}",
            cache["enabled"],
            cache["key"].as_str().unwrap_or("-"),
            cache["db"].as_str().unwrap_or("-")
        );
    }
}

fn print_response_text(response: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(response.as_bytes());
    if !response.ends_with('\n') {
        let _ = stdout.write_all(b"\n");
    }
    let _ = stdout.flush();
}

fn read_stdin_if_piped() -> Result<Option<String>> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Ok(None);
    }
    let mut buffer = String::new();
    stdin
        .lock()
        .read_to_string(&mut buffer)
        .context("read stdin")?;
    let text = buffer.strip_prefix('\u{feff}').unwrap_or(&buffer);
    Ok(Some(text.to_string()))
}

#[derive(Debug, Clone)]
struct PromptOutcome {
    provider: String,
    model: String,
    base_url: String,
    mode: String,
    cached: bool,
    response: String,
    files: Vec<PromptFile>,
    json_mode: bool,
    prompt_chars: usize,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
}

fn prompt_outcome_json(outcome: &PromptOutcome) -> Value {
    json!({
        "status": "ok",
        "provider": outcome.provider,
        "model": outcome.model,
        "base_url": outcome.base_url,
        "mode": outcome.mode,
        "cached": outcome.cached,
        "response": outcome.response,
        "files": outcome.files.iter().map(file_metadata).collect::<Vec<_>>(),
        "json": outcome.json_mode,
        "prompt_chars": outcome.prompt_chars,
        "temperature": outcome.temperature,
        "max_tokens": outcome.max_tokens,
    })
}

fn execute_prompt(
    args: &AiPromptArgs,
    ctx: &TbxContext,
    stdin: Option<&str>,
) -> Result<PromptOutcome> {
    let prepared = prepare_prompt(args, stdin)?;
    let config = args.ai.config()?;

    let mut request = ChatRequest::text(prepared.prompt.clone());
    if let Some(system) = &prepared.system {
        request = request.with_system(system.clone());
    }
    if prepared.schema.is_some() {
        request = request.with_json();
    }
    let request = args.ai.apply(request);

    let fingerprint = PromptFingerprint {
        provider: config.provider.as_str().to_string(),
        model: config.model.clone(),
        system: prepared.system.clone(),
        prompt: prepared.prompt.clone(),
        files: prepared.files.clone(),
        temperature: request.temperature,
        max_tokens: request.max_tokens,
        json_mode: request.json_mode,
        schema: prepared.schema.clone(),
    };
    let key = cache_key(&fingerprint);
    let use_cache = args.cache || !args.no_cache;

    if args.print_request {
        let cache =
            json!({"enabled": use_cache, "key": key, "db": args.cache_db.display().to_string()});
        let audit = request_audit_json(
            &config,
            &request,
            &prepared.files,
            prepared.schema.as_ref(),
            Some(cache),
        );
        if ctx.json {
            json_ok(&audit);
        } else {
            print_request_audit(&audit);
        }
        return Ok(PromptOutcome {
            provider: config.provider.as_str().to_string(),
            model: config.model.clone(),
            base_url: config.base_url.clone(),
            mode: mode_for(&config.base_url).to_string(),
            cached: false,
            response: String::new(),
            files: prepared.files,
            json_mode: request.json_mode,
            prompt_chars: prepared.prompt.chars().count(),
            temperature: request.temperature,
            max_tokens: request.max_tokens,
        });
    }

    let connection = if use_cache {
        Some(open_cache_db(&args.cache_db)?)
    } else {
        None
    };
    let mut cached = false;
    let mut response = None;
    if let Some(connection) = &connection {
        if let Some(hit) = cache_lookup(connection, &key)? {
            let valid = match &prepared.schema {
                Some(schema) => validate_json_output(schema, &hit.response).is_ok(),
                None => true,
            };
            if valid {
                cached = true;
                response = Some(hit.response);
            }
        }
    }
    let response = match response {
        Some(response) => response,
        None => {
            let client = AiClient::new(config.clone())?;
            let raw = client
                .complete(&request)
                .with_context(|| format!("{} prompt request failed", config.provider))?;
            if let Some(schema) = &prepared.schema {
                validate_json_output(schema, &raw)
                    .with_context(|| "model response does not satisfy --schema")?;
            }
            if let Some(connection) = &connection {
                cache_store(connection, &key, &fingerprint, &raw, now_unix_seconds())?;
            }
            raw
        }
    };

    let outcome = PromptOutcome {
        provider: config.provider.as_str().to_string(),
        model: config.model.clone(),
        base_url: config.base_url.clone(),
        mode: mode_for(&config.base_url).to_string(),
        cached,
        response,
        files: prepared.files,
        json_mode: request.json_mode,
        prompt_chars: prepared.prompt.chars().count(),
        temperature: request.temperature,
        max_tokens: request.max_tokens,
    };
    if ctx.json {
        json_ok(&prompt_outcome_json(&outcome));
    } else {
        print_response_text(&outcome.response);
    }
    Ok(outcome)
}

/// A conversation message included in chat history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

fn chat_role_label(role: &str) -> &str {
    match role {
        "user" => "User",
        "assistant" => "Assistant",
        "system" => "System",
        other => other,
    }
}

fn chat_message_cost(message: &ChatMessage) -> usize {
    message.content.chars().count() + message.role.chars().count() + 4
}

fn select_chat_history(history: &[ChatMessage], budget: usize) -> Vec<&ChatMessage> {
    let mut selected = Vec::new();
    let mut used = 0usize;
    for message in history.iter().rev() {
        let cost = chat_message_cost(message);
        if used + cost > budget {
            break;
        }
        used += cost;
        selected.push(message);
    }
    selected.reverse();
    selected
}

/// Build the chat prompt with the most recent messages within `budget` characters.
///
/// Returns the prompt and the number of prior messages included. The rendered
/// history is bounded by `budget`; the current message is appended after it.
pub fn compose_chat_prompt(
    history: &[ChatMessage],
    message: &str,
    budget: usize,
) -> (String, usize) {
    let selected = select_chat_history(history, budget);
    if selected.is_empty() {
        return (message.to_string(), 0);
    }
    let mut prompt = String::from("Conversation so far:\n\n");
    for entry in &selected {
        prompt.push_str(chat_role_label(&entry.role));
        prompt.push_str(": ");
        prompt.push_str(entry.content.trim_end());
        prompt.push_str("\n\n");
    }
    prompt.push_str("New user message:\n");
    prompt.push_str(message);
    (prompt, selected.len())
}

fn open_chat_db(path: &Path) -> Result<Connection> {
    create_parent_dir(path)?;
    let connection =
        Connection::open(path).with_context(|| format!("open chat log {}", path.display()))?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 provider TEXT,
                 model TEXT
             );
             CREATE TABLE IF NOT EXISTS messages (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 role TEXT NOT NULL,
                 content TEXT NOT NULL,
                 files TEXT,
                 provider TEXT,
                 model TEXT,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, id);",
        )
        .with_context(|| format!("initialize chat log {}", path.display()))?;
    Ok(connection)
}

fn ensure_chat_session(connection: &Connection, id: &str) -> Result<()> {
    connection
        .execute(
            "INSERT OR IGNORE INTO sessions (id, created_at, updated_at, provider, model) \
             VALUES (?1, ?2, ?2, NULL, NULL)",
            params![id, now_unix_millis()],
        )
        .with_context(|| format!("create chat session '{id}'"))?;
    Ok(())
}

fn generate_chat_session_id(connection: &Connection) -> Result<String> {
    for attempt in 0..1000u64 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let material = format!("{nanos}-{}-{attempt}", std::process::id());
        let hash = blake3::hash(material.as_bytes()).to_hex().to_string();
        let id = format!("s-{}", &hash[..12]);
        let exists: Option<i64> = connection
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![&id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Ok(id);
        }
    }
    bail!("could not generate a unique chat session id")
}

fn resolve_chat_session(connection: &Connection, args: &AiChatArgs) -> Result<String> {
    if let Some(session) = &args.session {
        let id = session.trim();
        if id.is_empty() {
            bail!("--session must not be empty");
        }
        ensure_chat_session(connection, id)?;
        return Ok(id.to_string());
    }
    if args.continue_latest {
        let latest: Option<String> = connection
            .query_row(
                "SELECT id FROM sessions ORDER BY updated_at DESC, rowid DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .context("find latest chat session")?;
        return latest.ok_or_else(|| {
            anyhow!(
                "no previous chat session found in {}; start one without --continue",
                args.log.display()
            )
        });
    }
    let id = generate_chat_session_id(connection)?;
    ensure_chat_session(connection, &id)?;
    Ok(id)
}

fn load_chat_history(connection: &Connection, session_id: &str) -> Result<Vec<ChatMessage>> {
    let mut statement = connection
        .prepare("SELECT role, content FROM messages WHERE session_id = ?1 ORDER BY id ASC")?;
    let rows = statement.query_map(params![session_id], |row| {
        Ok(ChatMessage {
            role: row.get(0)?,
            content: row.get(1)?,
        })
    })?;
    let mut messages = Vec::new();
    for row in rows {
        messages.push(row?);
    }
    Ok(messages)
}

fn insert_chat_message(
    connection: &Connection,
    session_id: &str,
    role: &str,
    content: &str,
    files: &[PromptFile],
    provider: &str,
    model: &str,
) -> Result<()> {
    let files_json = if files.is_empty() {
        None
    } else {
        Some(Value::Array(files.iter().map(file_metadata).collect()).to_string())
    };
    let now = now_unix_millis();
    connection
        .execute(
            "INSERT INTO messages (session_id, role, content, files, provider, model, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![session_id, role, content, files_json, provider, model, now],
        )
        .with_context(|| format!("store {role} message in session '{session_id}'"))?;
    connection
        .execute(
            "UPDATE sessions SET updated_at = ?1, provider = ?2, model = ?3 WHERE id = ?4",
            params![now, provider, model, session_id],
        )
        .with_context(|| format!("update chat session '{session_id}'"))?;
    Ok(())
}

#[derive(Debug, Clone)]
struct ChatTurnOutcome {
    // Read by tests; the response and history count are already reported through
    // stdout/JSON by the time a turn returns.
    #[allow(dead_code)]
    response: String,
    #[allow(dead_code)]
    history_messages: usize,
    printed_request: bool,
}

#[allow(clippy::too_many_arguments)]
fn send_chat_turn(
    connection: &Connection,
    ctx: &TbxContext,
    args: &AiChatArgs,
    config: &AiConfig,
    client: &AiClient,
    session_id: &str,
    message: &str,
    files: &[PromptFile],
) -> Result<ChatTurnOutcome> {
    let history = load_chat_history(connection, session_id)?;
    let user_content = compose_prompt(message.trim_end(), &render_files(files));
    if user_content.trim().is_empty() {
        bail!("message is empty");
    }
    let (prompt, history_messages) =
        compose_chat_prompt(&history, &user_content, CHAT_HISTORY_CHAR_BUDGET);

    let mut request = ChatRequest::text(prompt);
    if let Some(system) = args
        .system
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        request = request.with_system(system.to_string());
    }
    let request = args.ai.apply(request);
    let provider = config.provider.as_str();

    if args.print_request {
        let mut audit = request_audit_json(config, &request, files, None, None);
        audit["session"] = json!(session_id);
        audit["history_messages"] = json!(history_messages);
        if ctx.json {
            json_ok(&audit);
        } else {
            print_request_audit(&audit);
        }
        return Ok(ChatTurnOutcome {
            response: String::new(),
            history_messages,
            printed_request: true,
        });
    }

    // Persist the user message before calling the provider so a failed request
    // never loses what the user typed.
    insert_chat_message(
        connection,
        session_id,
        "user",
        &user_content,
        files,
        provider,
        &config.model,
    )?;
    let response = match client.complete(&request) {
        Ok(response) => response,
        Err(error) => {
            return Err(error).with_context(|| {
                format!("chat request failed; the user message was saved in session '{session_id}'")
            });
        }
    };
    insert_chat_message(
        connection,
        session_id,
        "assistant",
        &response,
        &[],
        provider,
        &config.model,
    )?;

    if ctx.json {
        json_ok(&json!({
            "status": "ok",
            "role": "assistant",
            "session": session_id,
            "provider": provider,
            "model": config.model,
            "content": response,
            "files": files.iter().map(file_metadata).collect::<Vec<_>>(),
            "history_messages": history_messages,
        }));
    } else {
        print_response_text(&response);
    }
    Ok(ChatTurnOutcome {
        response,
        history_messages,
        printed_request: false,
    })
}

fn run_chat(args: &AiChatArgs, ctx: &TbxContext) -> Result<()> {
    let mut current_session: Option<String> = None;
    let result = run_chat_inner(args, ctx, &mut current_session);
    if let Err(error) = &result {
        if ctx.json {
            let detail = format!("{error:#}");
            let mut data = json!({"status": "error", "error": detail});
            if let Some(session) = &current_session {
                data["session"] = json!(session);
            }
            json_error(&data, &detail);
        }
    }
    result
}

fn run_chat_inner(
    args: &AiChatArgs,
    ctx: &TbxContext,
    current_session: &mut Option<String>,
) -> Result<()> {
    if args.max_turns == Some(0) {
        bail!("--max-turns must be greater than 0");
    }
    let config = args.ai.config()?;
    let client = AiClient::new(config.clone())?;
    let connection = open_chat_db(&args.log)?;
    let session_id = resolve_chat_session(&connection, args)?;
    *current_session = Some(session_id.clone());
    if !ctx.quiet {
        eprintln!("session: {session_id}");
    }
    let files = load_prompt_files(&args.files)?;
    let mut seed_files_pending = !files.is_empty();

    let stdin = read_stdin_if_piped()?;
    if let Some(input) = stdin {
        let message = input.trim_end().to_string();
        if message.trim().is_empty() && files.is_empty() {
            bail!("no message provided on stdin");
        }
        let turn_files: &[PromptFile] = if seed_files_pending { &files } else { &[] };
        send_chat_turn(
            &connection,
            ctx,
            args,
            &config,
            &client,
            &session_id,
            &message,
            turn_files,
        )?;
        return Ok(());
    }

    let mut turns = 0usize;
    loop {
        if let Some(limit) = args.max_turns {
            if turns >= limit {
                break;
            }
        }
        if ctx.json {
            eprint!("> ");
            let _ = std::io::stderr().flush();
        } else {
            print!("> ");
            let _ = std::io::stdout().flush();
        }
        let mut line = String::new();
        let read = std::io::stdin()
            .read_line(&mut line)
            .context("read chat input")?;
        if read == 0 {
            break;
        }
        let message = line.trim_end_matches(['\r', '\n']).to_string();
        let trimmed = message.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "/quit" || trimmed == "/exit" {
            break;
        }
        let turn_files: &[PromptFile] = if seed_files_pending { &files } else { &[] };
        let outcome = send_chat_turn(
            &connection,
            ctx,
            args,
            &config,
            &client,
            &session_id,
            &message,
            turn_files,
        )?;
        seed_files_pending = false;
        turns += 1;
        if outcome.printed_request {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ProviderArg;
    use crate::test_support::{mock_ollama_sequence, test_ctx, tmpdir};
    use std::collections::VecDeque;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use tbx_ai_core::AiProvider;

    fn ai_options(base_url: Option<String>) -> AiOptions {
        AiOptions {
            provider: ProviderArg::Ollama,
            model: Some("test-model".to_string()),
            base_url,
            timeout: 5,
            local_only: false,
            temperature: None,
            max_tokens: None,
        }
    }

    fn prompt_args(
        prompt: Option<&str>,
        base_url: Option<String>,
        cache_db: PathBuf,
    ) -> AiPromptArgs {
        AiPromptArgs {
            prompt: prompt.map(str::to_string),
            files: Vec::new(),
            role: None,
            system: None,
            schema: None,
            template: None,
            cache: false,
            no_cache: false,
            cache_db,
            print_request: false,
            ai: ai_options(base_url),
        }
    }

    fn chat_args(log: PathBuf) -> AiChatArgs {
        AiChatArgs {
            session: None,
            continue_latest: false,
            files: Vec::new(),
            log,
            system: None,
            max_turns: None,
            print_request: false,
            ai: ai_options(None),
        }
    }

    fn test_config(provider: Provider, base_url: String) -> AiConfig {
        AiConfig {
            provider,
            model: "test-model".to_string(),
            base_url,
            api_key: None,
            timeout: Duration::from_secs(5),
        }
    }

    fn closed_local_base_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        format!("http://{address}")
    }

    fn sample_file(path: &str, content: &str) -> PromptFile {
        PromptFile {
            path: PathBuf::from(path),
            content: content.to_string(),
            bytes: content.len() as u64,
            blake3: blake3::hash(content.as_bytes()).to_hex().to_string(),
        }
    }

    #[test]
    fn prepare_prompt_does_not_require_stdin() {
        let dir = tmpdir("ai-prompt-basic");
        let args = prompt_args(Some("hello"), None, dir.join("cache.sqlite"));
        let prepared = prepare_prompt(&args, None).unwrap();
        assert_eq!(prepared.prompt, "hello");
        assert!(prepared.system.is_none());
        assert!(prepared.files.is_empty());
        assert!(prepared.schema.is_none());

        let with_stdin = prepare_prompt(&args, Some("piped text\n")).unwrap();
        assert_eq!(with_stdin.prompt, "hello\n\n--- stdin ---\npiped text");
    }

    #[test]
    fn stdin_alone_becomes_the_prompt() {
        let dir = tmpdir("ai-prompt-stdin");
        let args = prompt_args(None, None, dir.join("cache.sqlite"));
        let prepared = prepare_prompt(&args, Some("only stdin\n")).unwrap();
        assert_eq!(prepared.prompt, "only stdin");

        let empty = prepare_prompt(&args, Some("  \n")).unwrap_err();
        assert!(empty.to_string().contains("no prompt provided"));
        let missing = prepare_prompt(&args, None).unwrap_err();
        assert!(missing.to_string().contains("no prompt provided"));
    }

    #[test]
    fn file_context_is_labeled_and_bom_is_stripped() {
        let dir = tmpdir("ai-prompt-files");
        let path = dir.join("notes.md");
        fs::write(&path, "\u{feff}alpha beta\n").unwrap();
        let files = load_prompt_files(std::slice::from_ref(&path)).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].content, "alpha beta\n");
        assert_eq!(files[0].bytes, "\u{feff}alpha beta\n".len() as u64);
        assert_eq!(
            files[0].blake3,
            blake3::hash("\u{feff}alpha beta\n".as_bytes())
                .to_hex()
                .to_string()
        );

        let mut args = prompt_args(Some("Summarize"), None, dir.join("cache.sqlite"));
        args.files.push(path.clone());
        let prepared = prepare_prompt(&args, None).unwrap();
        assert!(prepared.prompt.starts_with("Summarize\n\n--- file: "));
        assert!(prepared.prompt.contains(&path.display().to_string()));
        assert!(prepared.prompt.contains("alpha beta"));
        assert!(!prepared.prompt.contains('\u{feff}'));
        assert_eq!(prepared.files.len(), 1);
    }

    #[test]
    fn template_expansion_is_single_pass() {
        assert_eq!(
            expand_template(
                "A {{input}} B {{files}} C {{prompt}}",
                "IN",
                "FILES",
                "PROMPT"
            ),
            "A IN B FILES C PROMPT"
        );
        assert_eq!(
            expand_template("{{input}}|{{files}}|{{prompt}}", "{{files}}", "F", "P"),
            "{{files}}|F|P"
        );
        assert_eq!(
            expand_template("{{unknown}} {{input}}", "X", "", ""),
            "{{unknown}} X"
        );
    }

    #[test]
    fn template_file_receives_input_and_files() {
        let dir = tmpdir("ai-prompt-template");
        let template = dir.join("review.md");
        fs::write(
            &template,
            "Review request:\n{{input}}\n\nContext:\n{{files}}\n",
        )
        .unwrap();
        let file = dir.join("src.txt");
        fs::write(&file, "fn main() {}").unwrap();
        let mut args = prompt_args(Some("Check this code"), None, dir.join("cache.sqlite"));
        args.template = Some(template);
        args.files.push(file.clone());
        let prepared = prepare_prompt(&args, None).unwrap();
        assert!(prepared
            .prompt
            .starts_with("Review request:\nCheck this code\n\nContext:"));
        assert!(prepared.prompt.contains("fn main() {}"));
        assert!(prepared.prompt.contains(&file.display().to_string()));
    }

    #[test]
    fn schema_validation_checks_type_required_properties_and_items() {
        let schema = json!({
            "type": "object",
            "required": ["name", "count"],
            "properties": {
                "name": {"type": "string"},
                "count": {"type": "integer"},
                "tags": {"type": "array", "items": {"type": "string"}}
            }
        });
        assert!(validate_json_output(&schema, r#"{"name":"x","count":2,"tags":["a"]}"#).is_ok());
        let missing = validate_json_output(&schema, r#"{"name":"x"}"#).unwrap_err();
        assert!(missing.to_string().contains("required property 'count'"));
        let wrong = validate_json_output(&schema, r#"{"name":"x","count":"two"}"#).unwrap_err();
        assert!(wrong.to_string().contains("$.count"));
        let bad_item =
            validate_json_output(&schema, r#"{"name":"x","count":2,"tags":[1]}"#).unwrap_err();
        assert!(bad_item.to_string().contains("$.tags[0]"));
        let invalid = validate_json_output(&schema, "not json").unwrap_err();
        assert!(invalid.to_string().contains("not valid JSON"));
        let not_integer = validate_json_output(&json!({"type": "integer"}), "2.5").unwrap_err();
        assert!(not_integer.to_string().contains("expected integer"));
    }

    #[test]
    fn schema_can_be_inline_or_a_file() {
        let inline = load_schema(r#"{"type":"object","required":["ok"]}"#).unwrap();
        assert_eq!(inline["required"][0], "ok");

        let dir = tmpdir("ai-prompt-schema");
        let path = dir.join("schema.json");
        fs::write(
            &path,
            "\u{feff}{\"type\":\"object\",\"properties\":{\"a\":{\"type\":\"string\"}}}",
        )
        .unwrap();
        let from_file = load_schema(path.to_str().unwrap()).unwrap();
        assert_eq!(from_file["properties"]["a"]["type"], "string");

        let dir = tmpdir("ai-prompt-schema-bad");
        let bad = dir.join("bad.json");
        fs::write(&bad, "[]").unwrap();
        assert!(load_schema(bad.to_str().unwrap()).is_err());
    }

    #[test]
    fn role_system_and_schema_build_the_system_prompt() {
        let dir = tmpdir("ai-prompt-system");
        let mut args = prompt_args(Some("Extract fields"), None, dir.join("cache.sqlite"));
        args.role = Some("You are a careful editor.".to_string());
        args.system = Some("Be brief.".to_string());
        args.schema = Some(
            r#"{"type":"object","required":["name"],"properties":{"name":{"type":"string"}}}"#
                .to_string(),
        );
        let prepared = prepare_prompt(&args, None).unwrap();
        let system = prepared.system.unwrap();
        assert!(system.starts_with("You are a careful editor.\n\nBe brief.\n\n"));
        assert!(system.contains("JSON schema"));
        assert!(system.contains("\"required\""));
        assert_eq!(prepared.schema.as_ref().unwrap()["type"], "object");
    }

    #[test]
    fn cache_key_changes_with_every_ingredient() {
        let base = PromptFingerprint {
            provider: "ollama".to_string(),
            model: "test-model".to_string(),
            system: Some("be brief".to_string()),
            prompt: "hello".to_string(),
            files: vec![sample_file("notes.md", "alpha")],
            temperature: Some(0.2),
            max_tokens: Some(100),
            json_mode: false,
            schema: None,
        };
        let key = cache_key(&base);
        assert_eq!(key, cache_key(&base.clone()));
        assert_eq!(key.len(), 64);

        let mut changed = base.clone();
        changed.provider = "openai".to_string();
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.model = "other-model".to_string();
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.system = Some("be verbose".to_string());
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.prompt = "hello again".to_string();
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.files = vec![sample_file("notes.md", "beta")];
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.temperature = Some(0.2 + f32::EPSILON);
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.temperature = None;
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.max_tokens = Some(200);
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.json_mode = true;
        assert_ne!(key, cache_key(&changed));

        let mut changed = base.clone();
        changed.schema = Some(json!({"type": "object"}));
        assert_ne!(key, cache_key(&changed));
    }

    #[test]
    fn cache_roundtrips_and_respects_changed_prompt() {
        let dir = tmpdir("ai-prompt-cache");
        let cache_db = dir.join("cache.sqlite");
        let server = mock_ollama_sequence(vec!["cached answer".to_string()]);
        let args = prompt_args(Some("hello"), Some(server), cache_db.clone());
        let ctx = test_ctx();

        let first = execute_prompt(&args, &ctx, None).unwrap();
        assert_eq!(first.response, "cached answer");
        assert!(!first.cached);
        assert_eq!(first.mode, "local");
        assert_eq!(first.provider, "ollama");
        assert_eq!(first.model, "test-model");

        // Point at a closed port: a cache miss would fail, so success proves the hit.
        let mut hit_args = args.clone();
        hit_args.ai.base_url = Some(closed_local_base_url());
        let second = execute_prompt(&hit_args, &ctx, None).unwrap();
        assert!(second.cached);
        assert_eq!(second.response, "cached answer");

        let connection = open_cache_db(&cache_db).unwrap();
        let (provider, model, prompt, system, files, response, created_at): (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            i64,
        ) = connection
            .query_row(
                "SELECT provider, model, prompt, system, files, response, created_at FROM ai_cache",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(provider, "ollama");
        assert_eq!(model, "test-model");
        assert_eq!(prompt, "hello");
        assert!(system.is_none());
        assert!(files.is_some());
        assert_eq!(response, "cached answer");
        assert!(created_at > 0);
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM ai_cache", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );

        // A different prompt must not reuse the cached response.
        let server = mock_ollama_sequence(vec!["fresh answer".to_string()]);
        let mut changed = args.clone();
        changed.prompt = Some("different".to_string());
        changed.ai.base_url = Some(server);
        let third = execute_prompt(&changed, &ctx, None).unwrap();
        assert!(!third.cached);
        assert_eq!(third.response, "fresh answer");
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM ai_cache", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn no_cache_skips_reads_and_writes() {
        let dir = tmpdir("ai-prompt-no-cache");
        let cache_db = dir.join("cache.sqlite");
        let server = mock_ollama_sequence(vec!["one".to_string(), "two".to_string()]);
        let mut args = prompt_args(Some("hello"), Some(server), cache_db.clone());
        args.no_cache = true;
        let ctx = test_ctx();
        let first = execute_prompt(&args, &ctx, None).unwrap();
        let second = execute_prompt(&args, &ctx, None).unwrap();
        assert_eq!(first.response, "one");
        assert_eq!(second.response, "two");
        assert!(!first.cached);
        assert!(!second.cached);
        assert!(!cache_db.exists());
    }

    #[test]
    fn failed_calls_are_not_cached() {
        let dir = tmpdir("ai-prompt-failure");
        let cache_db = dir.join("cache.sqlite");
        let args = prompt_args(
            Some("hello"),
            Some(closed_local_base_url()),
            cache_db.clone(),
        );
        let ctx = test_ctx();
        let error = execute_prompt(&args, &ctx, None).unwrap_err();
        assert!(format!("{error:#}").contains("request failed"));
        let connection = open_cache_db(&cache_db).unwrap();
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM ai_cache", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn print_request_never_reaches_the_provider() {
        let dir = tmpdir("ai-prompt-print");
        let cache_db = dir.join("cache.sqlite");
        let mut args = prompt_args(
            Some("hello"),
            Some(closed_local_base_url()),
            cache_db.clone(),
        );
        args.print_request = true;
        args.system = Some("be brief".to_string());
        let file = dir.join("notes.md");
        fs::write(&file, "some context").unwrap();
        args.files.push(file);
        let outcome = execute_prompt(&args, &test_ctx(), None).unwrap();
        assert_eq!(outcome.response, "");
        assert!(!cache_db.exists());
    }

    #[derive(Default)]
    struct RecordingState {
        requests: Vec<ChatRequest>,
        replies: VecDeque<String>,
    }

    struct RecordingProvider {
        state: Arc<Mutex<RecordingState>>,
    }

    impl AiProvider for RecordingProvider {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn complete(&self, request: &ChatRequest) -> Result<String> {
            self.state.lock().unwrap().requests.push(request.clone());
            Ok(self
                .state
                .lock()
                .unwrap()
                .replies
                .pop_front()
                .unwrap_or_else(|| "default reply".to_string()))
        }

        fn embed(&self, _model: &str, _inputs: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(Vec::new())
        }
    }

    fn recording_client(replies: &[&str]) -> (AiClient, Arc<Mutex<RecordingState>>) {
        let state = Arc::new(Mutex::new(RecordingState {
            requests: Vec::new(),
            replies: replies.iter().map(|reply| reply.to_string()).collect(),
        }));
        let client = AiClient::from_provider(Box::new(RecordingProvider {
            state: state.clone(),
        }));
        (client, state)
    }

    struct FailingProvider;

    impl AiProvider for FailingProvider {
        fn name(&self) -> &'static str {
            "failing"
        }

        fn complete(&self, _request: &ChatRequest) -> Result<String> {
            bail!("provider is down")
        }

        fn embed(&self, _model: &str, _inputs: &[String]) -> Result<Vec<Vec<f32>>> {
            bail!("provider is down")
        }
    }

    #[test]
    fn chat_log_creates_sessions_and_messages_tables() {
        let dir = tmpdir("ai-chat-schema");
        let log = dir.join("ai.sqlite");
        let connection = open_chat_db(&log).unwrap();
        let mut tables = Vec::new();
        {
            let mut statement = connection
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
                .unwrap();
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            for row in rows {
                tables.push(row.unwrap());
            }
        }
        assert!(tables.contains(&"sessions".to_string()));
        assert!(tables.contains(&"messages".to_string()));

        let message_columns = table_columns(&connection, "messages");
        for column in [
            "session_id",
            "role",
            "content",
            "files",
            "provider",
            "model",
        ] {
            assert!(
                message_columns.iter().any(|name| name == column),
                "missing {column}"
            );
        }
        let session_columns = table_columns(&connection, "sessions");
        for column in ["id", "created_at", "updated_at", "provider", "model"] {
            assert!(
                session_columns.iter().any(|name| name == column),
                "missing {column}"
            );
        }
        // Opening an existing log again must succeed.
        assert!(open_chat_db(&log).is_ok());
    }

    fn table_columns(connection: &Connection, table: &str) -> Vec<String> {
        let mut columns = Vec::new();
        let mut statement = connection
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let rows = statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap();
        for row in rows {
            columns.push(row.unwrap());
        }
        columns
    }

    #[test]
    fn chat_sessions_can_be_resumed_created_and_continued() {
        let dir = tmpdir("ai-chat-sessions");
        let log = dir.join("ai.sqlite");
        let connection = open_chat_db(&log).unwrap();

        let mut continue_args = chat_args(log.clone());
        continue_args.continue_latest = true;
        let error = resolve_chat_session(&connection, &continue_args).unwrap_err();
        assert!(error.to_string().contains("no previous chat session"));

        let mut named = chat_args(log.clone());
        named.session = Some("work".to_string());
        assert_eq!(resolve_chat_session(&connection, &named).unwrap(), "work");
        assert_eq!(resolve_chat_session(&connection, &named).unwrap(), "work");

        let new_id = resolve_chat_session(&connection, &chat_args(log.clone())).unwrap();
        assert_ne!(new_id, "work");
        connection
            .execute(
                "UPDATE sessions SET updated_at = 100 WHERE id = ?1",
                params!["work"],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE sessions SET updated_at = 200 WHERE id = ?1",
                params![&new_id],
            )
            .unwrap();
        assert_eq!(
            resolve_chat_session(&connection, &continue_args).unwrap(),
            new_id
        );
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);

        // The most recently updated session wins.
        connection
            .execute("UPDATE sessions SET updated_at = 300 WHERE id = 'work'", [])
            .unwrap();
        assert_eq!(
            resolve_chat_session(&connection, &continue_args).unwrap(),
            "work"
        );
    }

    #[test]
    fn chat_turn_persists_history_and_sends_bounded_context() {
        let dir = tmpdir("ai-chat-turns");
        let log = dir.join("ai.sqlite");
        let connection = open_chat_db(&log).unwrap();
        let session_id = resolve_chat_session(&connection, &chat_args(log.clone())).unwrap();
        let config = test_config(Provider::Ollama, closed_local_base_url());
        let (client, state) = recording_client(&["first reply", "second reply"]);
        let mut args = chat_args(log.clone());
        args.system = Some("be terse".to_string());
        args.ai.temperature = Some(0.2);
        args.ai.max_tokens = Some(64);
        let ctx = test_ctx();
        let files = vec![sample_file("notes.md", "alpha context")];

        let first = send_chat_turn(
            &connection,
            &ctx,
            &args,
            &config,
            &client,
            &session_id,
            "hello",
            &files,
        )
        .unwrap();
        assert_eq!(first.response, "first reply");
        assert_eq!(first.history_messages, 0);

        let stored_history = load_chat_history(&connection, &session_id).unwrap();
        assert_eq!(stored_history.len(), 2);
        assert_eq!(stored_history[0].role, "user");
        assert!(stored_history[0].content.contains("hello"));
        assert!(stored_history[0].content.contains("alpha context"));
        assert_eq!(stored_history[1].role, "assistant");
        assert_eq!(stored_history[1].content, "first reply");

        let (files_json, provider, model): (Option<String>, Option<String>, Option<String>) =
            connection
                .query_row(
                    "SELECT files, provider, model FROM messages WHERE role = 'user'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        assert!(files_json.unwrap().contains("notes.md"));
        assert_eq!(provider.as_deref(), Some("ollama"));
        assert_eq!(model.as_deref(), Some("test-model"));

        let second = send_chat_turn(
            &connection,
            &ctx,
            &args,
            &config,
            &client,
            &session_id,
            "again",
            &[],
        )
        .unwrap();
        assert_eq!(second.response, "second reply");
        assert_eq!(second.history_messages, 2);
        let stored_history = load_chat_history(&connection, &session_id).unwrap();
        assert_eq!(stored_history.len(), 4);

        let recorded = state.lock().unwrap();
        assert_eq!(recorded.requests.len(), 2);
        assert_eq!(recorded.requests[0].system.as_deref(), Some("be terse"));
        assert_eq!(recorded.requests[0].temperature, Some(0.2));
        assert_eq!(recorded.requests[0].max_tokens, Some(64));
        assert!(!recorded.requests[0].prompt.contains("Conversation so far"));
        assert!(recorded.requests[0].prompt.contains("hello"));
        assert!(recorded.requests[0].prompt.contains("notes.md"));
        assert!(recorded.requests[1].prompt.contains("Conversation so far"));
        assert!(recorded.requests[1].prompt.contains("first reply"));
        assert!(recorded.requests[1].prompt.contains("hello"));
        assert!(recorded.requests[1].prompt.contains("again"));
    }

    #[test]
    fn provider_failure_keeps_the_user_message() {
        let dir = tmpdir("ai-chat-failure");
        let log = dir.join("ai.sqlite");
        let connection = open_chat_db(&log).unwrap();
        let session_id = resolve_chat_session(&connection, &chat_args(log.clone())).unwrap();
        let config = test_config(Provider::Ollama, closed_local_base_url());
        let client = AiClient::from_provider(Box::new(FailingProvider));
        let args = chat_args(log);
        let ctx = test_ctx();
        let error = send_chat_turn(
            &connection,
            &ctx,
            &args,
            &config,
            &client,
            &session_id,
            "please remember this",
            &[],
        )
        .unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains("provider is down"));
        assert!(detail.contains("user message was saved"));
        let history = load_chat_history(&connection, &session_id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].role, "user");
        assert_eq!(history[0].content, "please remember this");
    }

    #[test]
    fn print_request_does_not_call_or_persist() {
        let dir = tmpdir("ai-chat-print");
        let log = dir.join("ai.sqlite");
        let connection = open_chat_db(&log).unwrap();
        let session_id = resolve_chat_session(&connection, &chat_args(log.clone())).unwrap();
        let config = test_config(Provider::Ollama, closed_local_base_url());
        let (client, state) = recording_client(&[]);
        let mut args = chat_args(log);
        args.print_request = true;
        let outcome = send_chat_turn(
            &connection,
            &test_ctx(),
            &args,
            &config,
            &client,
            &session_id,
            "hello",
            &[],
        )
        .unwrap();
        assert!(outcome.printed_request);
        assert!(state.lock().unwrap().requests.is_empty());
        assert!(load_chat_history(&connection, &session_id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn chat_prompt_history_is_bounded_by_the_character_budget() {
        let history = vec![
            ChatMessage {
                role: "user".to_string(),
                content: "a".repeat(100),
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "b".repeat(100),
            },
            ChatMessage {
                role: "user".to_string(),
                content: "c".repeat(100),
            },
        ];
        let (prompt, included) = compose_chat_prompt(&history, "now", 230);
        assert_eq!(included, 2);
        assert!(prompt.contains(&"c".repeat(100)));
        assert!(prompt.contains(&"b".repeat(100)));
        assert!(!prompt.contains(&"a".repeat(100)));
        assert!(prompt.ends_with("New user message:\nnow"));

        let history_part = prompt.split("New user message:\n").next().unwrap();
        assert!(history_part.chars().count() <= 230 + "Conversation so far:\n\n".chars().count());

        let (only_recent, included) = compose_chat_prompt(&history, "now", 220);
        assert_eq!(included, 1);
        assert!(!only_recent.contains(&"b".repeat(100)));

        let (bare, included) = compose_chat_prompt(&history, "now", 0);
        assert_eq!(included, 0);
        assert_eq!(bare, "now");
        assert_eq!(
            compose_chat_prompt(&[], "only", 100),
            ("only".to_string(), 0)
        );
    }
}
