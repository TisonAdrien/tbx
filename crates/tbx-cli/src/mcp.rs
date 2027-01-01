//! Minimal Model Context Protocol server over stdio.
//!
//! The server exposes allow-listed top-level `tbx` commands as MCP tools. Each
//! tool takes an `args` array that is forwarded verbatim as argv after the
//! command name. Commands are always executed directly (never through a
//! shell), with a timeout, captured output and an opt-in read-only policy.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context as _, Result};
use clap::{Args, ValueEnum};
use serde_json::{json, Value};
use tbx_core::Context;

use crate::schema::CatalogEntry;

const DEFAULT_ALLOW: &str = "search,doc,doctor,schema,checksum,data,web";
const MAX_ARGS: usize = 256;
const MAX_ARG_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Subcommand, Debug)]
pub enum McpCmd {
    /// Serve tbx commands to an MCP client over stdio
    Serve(McpServeArgs),
}

use clap::Subcommand;

#[derive(Args, Debug, Clone)]
pub struct McpServeArgs {
    /// Transport to use (only stdio is supported)
    #[arg(long, value_enum, default_value_t = Transport::Stdio)]
    pub transport: Transport,

    /// Top-level commands to expose (comma-separated)
    #[arg(long, value_delimiter = ',', default_value = DEFAULT_ALLOW)]
    pub allow: Vec<String>,

    /// Reject output/mutation flags and mutating subcommands
    #[arg(long)]
    pub readonly: bool,

    /// Maximum runtime of a single tool call, in seconds
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Path to the tbx executable (defaults to this binary or `tbx` on PATH)
    #[arg(long, hide = true)]
    pub tbx_bin: Option<PathBuf>,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Stdio,
}

#[derive(Debug, Clone)]
pub struct CallOutput {
    pub success: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub type Runner = Arc<dyn Fn(&[String]) -> Result<CallOutput> + Send + Sync>;

/// JSON-RPC/MCP handler with an injectable runner (used by tests too).
pub struct McpServer {
    tools: BTreeMap<String, String>,
    readonly: bool,
    runner: Runner,
    audit: Option<PathBuf>,
}

impl McpServer {
    pub fn new(
        catalog: &[CatalogEntry],
        allow: &[String],
        readonly: bool,
        runner: Runner,
        audit: Option<PathBuf>,
    ) -> Result<Self> {
        let mut tools = BTreeMap::new();
        let known = catalog
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>();
        for name in allow {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !known.contains(&name) {
                bail!("unknown command in --allow: {name}");
            }
            let entry = catalog.iter().find(|entry| entry.name == name).unwrap();
            let mut description = if entry.about.is_empty() {
                format!("Run `tbx {name}`")
            } else {
                format!("tbx {name}: {}", entry.about)
            };
            if !entry.subcommands.is_empty() {
                description.push_str(&format!("\nSubcommands: {}", entry.subcommands.join(", ")));
            }
            description.push_str(
                "\nArguments are passed as argv after the command name, including \
                 the subcommand as the first element. Example: {\"args\":[\"query\",\"invoice\"]}.",
            );
            tools.insert(name.to_string(), description);
        }
        if tools.is_empty() {
            bail!("no commands exposed; use --allow to select at least one");
        }
        Ok(Self {
            tools,
            readonly,
            runner,
            audit,
        })
    }

    /// Handle one JSON-RPC line. Returns the response line, if any.
    pub fn handle_line(&self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                return Some(
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": {"code": -32700, "message": format!("parse error: {error}")}
                    })
                    .to_string(),
                );
            }
        };
        self.handle_message(message).map(|value| value.to_string())
    }

    fn handle_message(&self, message: Value) -> Option<Value> {
        let Some(object) = message.as_object() else {
            return Some(error_response(
                Value::Null,
                -32600,
                "invalid request: expected a JSON object",
            ));
        };
        let id = object.get("id").cloned();
        let method = object.get("method").and_then(Value::as_str);
        let Some(method) = method else {
            return Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "invalid request: missing method",
            ));
        };
        let params = object.get("params").cloned().unwrap_or(Value::Null);

        // Notifications (no id) never receive a response.
        let id = id?;

        let result = match method {
            "initialize" => {
                let protocol = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                Ok(json!({
                    "protocolVersion": protocol,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "tbx", "version": env!("CARGO_PKG_VERSION")}
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                let tools = self
                    .tools
                    .iter()
                    .map(|(name, description)| {
                        json!({
                            "name": name,
                            "description": description,
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "args": {
                                        "type": "array",
                                        "items": {"type": "string"},
                                        "description": "Arguments after the tbx command name; include the subcommand first."
                                    }
                                },
                                "required": ["args"],
                                "additionalProperties": false
                            }
                        })
                    })
                    .collect::<Vec<_>>();
                Ok(json!({"tools": tools}))
            }
            "tools/call" => match self.call_tool(&params) {
                Ok(result) => Ok(result),
                Err(ToolError::InvalidParams(message)) => Err((-32602, message)),
                Err(ToolError::Execution(message)) => Ok(json!({
                    "content": [{"type": "text", "text": message}],
                    "isError": true
                })),
            },
            other => Err((-32601, format!("method not found: {other}"))),
        };

        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => error_response(id, code, &message),
        })
    }

    fn call_tool(&self, params: &Value) -> std::result::Result<Value, ToolError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidParams("missing tool name".to_string()))?;
        let Some(_description) = self.tools.get(name) else {
            return Err(ToolError::InvalidParams(format!(
                "tool not exposed: {name}"
            )));
        };
        let arguments = params
            .get("arguments")
            .and_then(Value::as_object)
            .ok_or_else(|| ToolError::InvalidParams("arguments must be an object".to_string()))?;
        let raw = arguments
            .get("args")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ToolError::InvalidParams("arguments.args must be an array".to_string())
            })?;
        if raw.len() > MAX_ARGS {
            return Err(ToolError::InvalidParams(format!(
                "too many arguments ({} > {MAX_ARGS})",
                raw.len()
            )));
        }
        let mut args = Vec::with_capacity(raw.len());
        let mut total = 0usize;
        for value in raw {
            let arg = value.as_str().ok_or_else(|| {
                ToolError::InvalidParams("every arg must be a string".to_string())
            })?;
            total += arg.len();
            if arg.len() > MAX_ARG_BYTES || total > MAX_ARG_BYTES * 4 {
                return Err(ToolError::InvalidParams(
                    "arguments are too large".to_string(),
                ));
            }
            if arg.contains('\0') {
                return Err(ToolError::InvalidParams(
                    "arguments must not contain NUL bytes".to_string(),
                ));
            }
            args.push(arg.to_string());
        }

        if self.readonly {
            if let Some(reason) = readonly_violation(name, &args) {
                return Err(ToolError::Execution(reason));
            }
        }

        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(name.to_string());
        argv.extend(args.iter().cloned());

        let started = Instant::now();
        let outcome = (self.runner)(&argv);
        let elapsed = started.elapsed().as_millis() as u64;
        let (success, exit_code) = match &outcome {
            Ok(output) => (output.success, output.exit_code),
            Err(_) => (false, -1),
        };
        self.audit(name, &args, success, exit_code, elapsed);

        match outcome {
            Ok(output) => {
                let mut text = output.stdout;
                if !output.stderr.is_empty() {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str("[stderr]\n");
                    text.push_str(&output.stderr);
                }
                if text.is_empty() {
                    text = format!("(no output, exit code {})", output.exit_code);
                }
                Ok(json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": !output.success
                }))
            }
            Err(error) => Ok(json!({
                "content": [{"type": "text", "text": format!("failed to run tbx: {error:#}")}],
                "isError": true
            })),
        }
    }

    fn audit(&self, tool: &str, args: &[String], success: bool, exit_code: i32, duration_ms: u64) {
        let Some(path) = &self.audit else {
            return;
        };
        let record = json!({
            "timestamp_ms": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0),
            "tool": tool,
            "args": args,
            "success": success,
            "exit_code": exit_code,
            "duration_ms": duration_ms
        });
        let _ = append_jsonl(path, &record);
    }
}

#[derive(Debug)]
enum ToolError {
    InvalidParams(String),
    Execution(String),
}

fn readonly_violation(tool: &str, args: &[String]) -> Option<String> {
    const DENIED_FLAGS: &[&str] = &[
        "--apply",
        "--overwrite",
        "--delete",
        "--yes",
        "--force",
        "--move-to",
        "--write",
        "--encrypt-recipient",
        "--identity",
        "--cookies",
        "--output",
        "-o",
    ];
    for arg in args {
        let flag = arg.split('=').next().unwrap_or(arg);
        if DENIED_FLAGS.contains(&flag) {
            return Some(format!(
                "read-only mode: argument '{flag}' is not allowed (server started with --readonly)"
            ));
        }
    }
    let subcommand = args.first().map(String::as_str).unwrap_or("");
    let denied = match tool {
        "batch" | "serve" | "download" | "mcp" => {
            Some("this command has side effects or starts a server")
        }
        "search" if subcommand == "index" => Some("search index writes the search database"),
        "ai" if subcommand == "chat" => Some("ai chat writes the session log"),
        "ai" if subcommand == "prompt"
            && !args
                .iter()
                .any(|arg| arg == "--no-cache" || arg == "--print-request") =>
        {
            Some("ai prompt writes the response cache (pass --no-cache or --print-request)")
        }
        _ => None,
    };
    denied.map(|reason| format!("read-only mode: {reason}"))
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

fn append_jsonl(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open audit log {}", path.display()))?;
    writeln!(file, "{value}").with_context(|| format!("write audit log {}", path.display()))?;
    Ok(())
}

/// Run the stdio MCP server.
pub fn serve(args: &McpServeArgs, ctx: &Context, catalog: &[CatalogEntry]) -> Result<()> {
    if args.transport != Transport::Stdio {
        bail!("only the stdio transport is supported");
    }
    if ctx.dry_run {
        bail!("mcp serve cannot be used with --dry-run");
    }
    let binary = resolve_tbx_bin(args)?;
    let timeout = Duration::from_secs(args.timeout.max(1));
    let binary_for_runner = binary.clone();
    let runner: Runner =
        Arc::new(move |argv: &[String]| run_tbx(&binary_for_runner, argv, timeout));
    let audit = Some(PathBuf::from(".tbx").join("mcp-audit.jsonl"));
    let server = McpServer::new(catalog, &args.allow, args.readonly, runner, audit)?;

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in BufReader::new(stdin.lock()).lines() {
        let line = line.context("read MCP request")?;
        if let Some(response) = server.handle_line(&line) {
            writeln!(out, "{response}").context("write MCP response")?;
            out.flush().context("flush MCP response")?;
        }
    }
    Ok(())
}

fn resolve_tbx_bin(args: &McpServeArgs) -> Result<PathBuf> {
    if let Some(path) = &args.tbx_bin {
        return Ok(path.clone());
    }
    if let Ok(value) = std::env::var("TBX_BIN") {
        if !value.trim().is_empty() {
            return Ok(PathBuf::from(value));
        }
    }
    let exe = std::env::current_exe().context("locate current executable")?;
    let is_tbx = exe
        .file_stem()
        .and_then(|name| name.to_str())
        .map(|name| name == "tbx")
        .unwrap_or(false);
    if is_tbx {
        return Ok(exe);
    }
    if let Some(path) = tbx_tools::util::which("tbx") {
        return Ok(path);
    }
    bail!("could not locate the tbx executable; pass --tbx-bin or set TBX_BIN");
}

fn run_tbx(binary: &Path, argv: &[String], timeout: Duration) -> Result<CallOutput> {
    let mut child = Command::new(binary)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawn {} {}", binary.display(), argv.join(" ")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || read_capped(stdout, MAX_OUTPUT_BYTES));
    let stderr_reader = std::thread::spawn(move || read_capped(stderr, MAX_OUTPUT_BYTES));

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().context("wait for tbx child")? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(CallOutput {
                success: false,
                exit_code: 124,
                stdout: String::new(),
                stderr: format!(
                    "timed out after {} seconds: tbx {}",
                    timeout.as_secs(),
                    argv.join(" ")
                ),
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout reader panicked"))?
        .unwrap_or_default();
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stderr reader panicked"))?
        .unwrap_or_default();
    Ok(CallOutput {
        success: status.success(),
        exit_code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

fn read_capped<R: Read>(reader: Option<R>, cap: usize) -> Result<String> {
    let Some(mut reader) = reader else {
        return Ok(String::new());
    };
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer).context("read child output")?;
        if read == 0 {
            break;
        }
        if bytes.len() < cap {
            let take = read.min(cap - bytes.len());
            bytes.extend_from_slice(&buffer[..take]);
        }
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if bytes.len() >= cap {
        text.push_str("\n[output truncated]");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn catalog() -> Vec<CatalogEntry> {
        vec![
            CatalogEntry {
                name: "search".to_string(),
                about: "Search documents".to_string(),
                subcommands: vec!["query".to_string(), "index".to_string()],
            },
            CatalogEntry {
                name: "doc".to_string(),
                about: "Document conversion".to_string(),
                subcommands: vec!["to-md".to_string()],
            },
            CatalogEntry {
                name: "ai".to_string(),
                about: "AI tools".to_string(),
                subcommands: vec!["prompt".to_string(), "chat".to_string()],
            },
        ]
    }

    fn server(readonly: bool) -> McpServer {
        let runner: Runner = Arc::new(|argv| {
            Ok(CallOutput {
                success: true,
                exit_code: 0,
                stdout: format!("ran {}", argv.join(" ")),
                stderr: String::new(),
            })
        });
        McpServer::new(
            &catalog(),
            &["search".to_string(), "doc".to_string(), "ai".to_string()],
            readonly,
            runner,
            None,
        )
        .unwrap()
    }

    fn request(server: &McpServer, value: Value) -> Value {
        let response = server
            .handle_line(&value.to_string())
            .expect("request must return a response");
        serde_json::from_str(&response).unwrap()
    }

    #[test]
    fn initializes_and_lists_tools() {
        let server = server(true);
        let init = request(
            &server,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "tbx");

        let list = request(
            &server,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        );
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        let search = tools.iter().find(|tool| tool["name"] == "search").unwrap();
        assert!(search["description"].as_str().unwrap().contains("query"));
        assert_eq!(search["inputSchema"]["required"][0], "args");
    }

    #[test]
    fn calls_allowlisted_tool_and_forwards_args() {
        let server = server(true);
        let response = request(
            &server,
            json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"search","arguments":{"args":["query","invoice"]}}
            }),
        );
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "ran search query invoice"
        );
    }

    #[test]
    fn readonly_rejects_writes_and_mutating_subcommands() {
        let server = server(true);
        for args in [
            json!(["doc", "to-md", "a.pdf", "--apply"]),
            json!(["doc", "to-md", "a.pdf", "-o", "out"]),
            json!(["search", "index", "."]),
            json!(["ai", "prompt", "hello"]),
            json!(["ai", "chat"]),
        ] {
            let response = request(
                &server,
                json!({
                    "jsonrpc":"2.0","id":4,"method":"tools/call",
                    "params":{"name":args[0],"arguments":{"args":args.as_array().unwrap()[1..]}}
                }),
            );
            assert_eq!(response["result"]["isError"], true);
            assert!(response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("read-only mode"));
        }
        let preview = request(
            &server,
            json!({
                "jsonrpc":"2.0","id":8,"method":"tools/call",
                "params":{"name":"ai","arguments":{"args":["prompt","--no-cache","hello"]}}
            }),
        );
        assert_eq!(preview["result"]["isError"], false);
    }

    #[test]
    fn writable_mode_allows_apply() {
        let server = server(false);
        let response = request(
            &server,
            json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"doc","arguments":{"args":["to-md","a.pdf","--apply"]}}
            }),
        );
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "ran doc to-md a.pdf --apply"
        );
    }

    #[test]
    fn rejects_unknown_tool_and_bad_params() {
        let server = server(true);
        let unknown = request(
            &server,
            json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"hash","arguments":{"args":["x"]}}
            }),
        );
        assert_eq!(unknown["error"]["code"], -32602);

        let bad = request(
            &server,
            json!({
                "jsonrpc":"2.0","id":7,"method":"tools/call",
                "params":{"name":"search","arguments":{"args":["x", 1]}}
            }),
        );
        assert_eq!(bad["error"]["code"], -32602);
    }

    #[test]
    fn notifications_get_no_response() {
        let server = server(true);
        assert!(server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());
        assert!(server.handle_line("").is_none());
    }

    #[test]
    fn parse_errors_use_null_id() {
        let server = server(true);
        let response = server.handle_line("{not json");
        let value: Value = serde_json::from_str(&response.unwrap()).unwrap();
        assert_eq!(value["error"]["code"], -32700);
        assert!(value["id"].is_null());
    }

    #[test]
    fn rejects_tools_outside_allowlist_at_construction() {
        let runner: Runner = Arc::new(|_| {
            Ok(CallOutput {
                success: true,
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        });
        let result = McpServer::new(&catalog(), &["nope".to_string()], true, runner, None);
        let error = match result {
            Ok(_) => panic!("unknown allowlisted command must be rejected"),
            Err(error) => error,
        };
        assert!(format!("{error:#}").contains("unknown command"));
    }
}
