//! Small local static HTTP server for previews and local development.

use anyhow::{anyhow, bail, Context as _, Result};
use clap::Args;
use serde_json::json;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;
use tbx_core::{json_error, json_ok, Context as TbxContext, Tool};
use tiny_http::{Header, Response, Server, StatusCode};

#[derive(Args, Debug)]
pub struct ServeArgs {
    /// Directory to serve
    #[arg(default_value = ".")]
    pub dir: PathBuf,

    /// Bind address
    #[arg(long, default_value = "127.0.0.1")]
    pub bind: String,

    /// Port (0 selects a free port)
    #[arg(short, long, default_value_t = 8080)]
    pub port: u16,

    /// Index file name for directories
    #[arg(long, default_value = "index.html")]
    pub index: String,

    /// Serve the index file for unknown paths (single-page apps)
    #[arg(long)]
    pub spa: bool,

    /// Add permissive CORS headers
    #[arg(long)]
    pub cors: bool,
}

pub struct ServeTool {
    pub args: ServeArgs,
}

impl Tool for ServeTool {
    fn name(&self) -> &'static str {
        "serve"
    }

    fn description(&self) -> &'static str {
        "Serve a directory over local HTTP"
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        let root = fs::canonicalize(&self.args.dir)
            .with_context(|| format!("resolve {}", self.args.dir.display()))?;
        if !root.is_dir() {
            bail!("{} is not a directory", self.args.dir.display());
        }

        let settings = ServeSettings {
            index: self.args.index.clone(),
            spa: self.args.spa,
            cors: self.args.cors,
        };
        let address = format!("{}:{}", self.args.bind, self.args.port);
        let server = Server::http(&address).map_err(|error| anyhow!("bind {address}: {error}"))?;
        let socket = server
            .server_addr()
            .to_ip()
            .ok_or_else(|| anyhow!("server is not listening on a TCP address"))?;
        let url = format!("http://{socket}/");

        if ctx.json {
            json_ok(&json!({
                "status": "listening",
                "url": url,
                "root": root.to_string_lossy(),
            }));
        } else {
            ctx.say(&format!("Serving {} at {url}", root.display()));
        }

        for request in server.incoming_requests() {
            let started = Instant::now();
            let method = request.method().as_str().to_string();
            let url_path = request.url().to_string();
            let range = request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Range"))
                .map(|header| header.value.as_str().to_string());
            let response = handle_request(&root, &settings, &method, &url_path, range.as_deref());
            let status = response.status;
            let bytes = response.body.len();
            if let Err(error) = send_response(request, response) {
                ctx.detail(&format!("failed to send response: {error}"));
            }
            let duration_ms = started.elapsed().as_millis();
            if ctx.json {
                let value = json!({
                    "method": method,
                    "path": url_path,
                    "status": status,
                    "bytes": bytes,
                    "duration_ms": duration_ms,
                });
                if status >= 400 {
                    json_error(&value, &format!("HTTP {status}"));
                } else {
                    json_ok(&value);
                }
            } else {
                ctx.say(&format!(
                    "{method} {url_path} {status} {bytes} {duration_ms}ms"
                ));
            }
        }
        Ok(())
    }
}

struct ServeSettings {
    index: String,
    spa: bool,
    cors: bool,
}

struct ServeResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn handle_request(
    root: &Path,
    settings: &ServeSettings,
    method: &str,
    url: &str,
    range: Option<&str>,
) -> ServeResponse {
    if method == "OPTIONS" {
        let mut response = empty_response(204);
        response.headers.push((
            "Access-Control-Allow-Methods".to_string(),
            "GET, HEAD, OPTIONS".to_string(),
        ));
        response.headers.push((
            "Access-Control-Allow-Headers".to_string(),
            "Range".to_string(),
        ));
        return with_cors(response, settings);
    }
    if method != "GET" && method != "HEAD" {
        let mut response = error_response(405, "method not allowed");
        response
            .headers
            .push(("Allow".to_string(), "GET, HEAD, OPTIONS".to_string()));
        return with_cors(response, settings);
    }

    let root = match fs::canonicalize(root) {
        Ok(path) => path,
        Err(_) => return with_cors(error_response(500, "failed to resolve root"), settings),
    };

    let (raw_path, _) = url.split_once('?').unwrap_or((url, ""));
    let raw_path = raw_path.split('#').next().unwrap_or(raw_path);
    let decoded = percent_decode(raw_path);
    let relative = decoded.trim_start_matches('/');
    let mut target = root.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => target.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return with_cors(error_response(400, "invalid path"), settings);
            }
        }
    }

    if target.exists() {
        target = match fs::canonicalize(&target) {
            Ok(path) if path.starts_with(&root) => path,
            Ok(_) => return with_cors(error_response(404, "not found"), settings),
            Err(_) => return with_cors(error_response(404, "not found"), settings),
        };
    }

    if target.is_dir() {
        if !raw_path.ends_with('/') {
            let mut response = empty_response(301);
            response
                .headers
                .push(("Location".to_string(), format!("{raw_path}/")));
            return with_cors(response, settings);
        }
        let index = target.join(&settings.index);
        if index.is_file() {
            return with_cors(serve_file(&index, method, range), settings);
        }
        return with_cors(directory_listing(&root, &target, &decoded), settings);
    }

    if target.is_file() {
        if raw_path.ends_with('/') {
            return with_cors(error_response(404, "not found"), settings);
        }
        return with_cors(serve_file(&target, method, range), settings);
    }

    if settings.spa {
        let index = root.join(&settings.index);
        if index.is_file() {
            return with_cors(serve_file(&index, method, None), settings);
        }
    }

    with_cors(error_response(404, "not found"), settings)
}

fn serve_file(path: &Path, method: &str, range: Option<&str>) -> ServeResponse {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(_) => return error_response(500, "failed to read file"),
    };
    let mut headers = vec![
        ("Content-Type".to_string(), mime_type(path).to_string()),
        ("Accept-Ranges".to_string(), "bytes".to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
    ];

    let (status, body) = if let Some(range_header) = range {
        match parse_range(range_header, data.len()) {
            Ok((start, end)) => {
                headers.push((
                    "Content-Range".to_string(),
                    format!("bytes {start}-{end}/{}", data.len()),
                ));
                (206, data[start..=end].to_vec())
            }
            Err(()) => {
                headers.push((
                    "Content-Range".to_string(),
                    format!("bytes */{}", data.len()),
                ));
                return ServeResponse {
                    status: 416,
                    headers,
                    body: b"range not satisfiable".to_vec(),
                };
            }
        }
    } else {
        (200, data)
    };

    ServeResponse {
        status,
        headers,
        body: if method == "HEAD" { Vec::new() } else { body },
    }
}

fn directory_listing(root: &Path, directory: &Path, url_path: &str) -> ServeResponse {
    let mut entries: Vec<(String, bool)> = match fs::read_dir(directory) {
        Ok(reader) => reader
            .filter_map(|entry| entry.ok())
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().to_string(),
                    entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false),
                )
            })
            .collect(),
        Err(_) => return error_response(500, "failed to list directory"),
    };
    entries.sort_by(|left, right| left.0.cmp(&right.0));

    let display_path = if url_path.is_empty() { "/" } else { url_path };
    let title = format!("Index of {}", html_escape(display_path));
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head><body><h1>{title}</h1><ul>"
    );
    if directory != root {
        html.push_str("<li><a href=\"../\">../</a></li>");
    }
    for (name, is_dir) in entries {
        let suffix = if is_dir { "/" } else { "" };
        html.push_str(&format!(
            "<li><a href=\"{}{}\">{}{}</a></li>",
            percent_encode(&name),
            suffix,
            html_escape(&name),
            suffix
        ));
    }
    html.push_str("</ul></body></html>");
    ServeResponse {
        status: 200,
        headers: vec![(
            "Content-Type".to_string(),
            "text/html; charset=utf-8".to_string(),
        )],
        body: html.into_bytes(),
    }
}

fn send_response(request: tiny_http::Request, response: ServeResponse) -> Result<()> {
    let mut output =
        Response::from_data(response.body).with_status_code(StatusCode(response.status));
    for (name, value) in response.headers {
        let header = Header::from_bytes(name.as_bytes(), value.as_bytes())
            .map_err(|_| anyhow!("invalid response header {name}"))?;
        output = output.with_header(header);
    }
    request
        .respond(output)
        .map_err(|error| anyhow!("send response: {error}"))
}

fn with_cors(mut response: ServeResponse, settings: &ServeSettings) -> ServeResponse {
    if settings.cors {
        response
            .headers
            .push(("Access-Control-Allow-Origin".to_string(), "*".to_string()));
    }
    response
}

fn empty_response(status: u16) -> ServeResponse {
    ServeResponse {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn error_response(status: u16, message: &str) -> ServeResponse {
    ServeResponse {
        status,
        headers: vec![(
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        )],
        body: format!("{message}\n").into_bytes(),
    }
}

fn parse_range(header: &str, length: usize) -> Result<(usize, usize), ()> {
    let spec = header.strip_prefix("bytes=").ok_or(())?;
    if spec.contains(',') {
        return Err(());
    }
    let (start, end) = spec.split_once('-').ok_or(())?;
    if length == 0 {
        return Err(());
    }
    let (start, end) = if start.is_empty() {
        let suffix: usize = end.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        (length.saturating_sub(suffix), length - 1)
    } else {
        let start: usize = start.parse().map_err(|_| ())?;
        let end = if end.is_empty() {
            length - 1
        } else {
            end.parse::<usize>().map_err(|_| ())?.min(length - 1)
        };
        (start, end)
    };
    if start > end || start >= length {
        return Err(());
    }
    Ok((start, end))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                output.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).to_string()
}

fn percent_encode(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("pdf") => "application/pdf",
        Some("wasm") => "application/wasm",
        Some("xml") => "application/xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn tmpdir(name: &str) -> PathBuf {
        let counter = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "tbx-serve-test-{name}-{}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings() -> ServeSettings {
        ServeSettings {
            index: "index.html".to_string(),
            spa: false,
            cors: false,
        }
    }

    #[test]
    fn serves_index_file_for_root() {
        let dir = tmpdir("index");
        fs::write(dir.join("index.html"), "<h1>Hello</h1>").unwrap();
        let response = handle_request(&dir, &settings(), "GET", "/", None);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"<h1>Hello</h1>");
        assert_eq!(
            response
                .headers
                .iter()
                .find(|(name, _)| name == "Content-Type")
                .map(|(_, value)| value.as_str()),
            Some("text/html; charset=utf-8")
        );
    }

    #[test]
    fn lists_directories_and_blocks_traversal() {
        let dir = tmpdir("listing");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), "hello").unwrap();
        fs::write(dir.join("sub").join("b.txt"), "world").unwrap();

        let response = handle_request(&dir, &settings(), "GET", "/", None);
        assert_eq!(response.status, 200);
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("a.txt"));
        assert!(body.contains("sub/"));

        let response = handle_request(&dir, &settings(), "GET", "/../etc/passwd", None);
        assert_eq!(response.status, 400);
    }

    #[test]
    fn supports_range_requests() {
        let dir = tmpdir("range");
        fs::write(dir.join("data.txt"), "abcdef").unwrap();
        let response = handle_request(&dir, &settings(), "GET", "/data.txt", Some("bytes=2-4"));
        assert_eq!(response.status, 206);
        assert_eq!(response.body, b"cde");
        assert!(response
            .headers
            .iter()
            .any(|(name, value)| name == "Content-Range" && value == "bytes 2-4/6"));
    }

    #[test]
    fn spa_falls_back_to_index_and_cors_is_added() {
        let dir = tmpdir("spa");
        fs::write(dir.join("index.html"), "app").unwrap();
        let mut cfg = settings();
        cfg.spa = true;
        let response = handle_request(&dir, &cfg, "GET", "/missing/route", None);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"app");

        let mut cors = settings();
        cors.cors = true;
        let response = handle_request(&dir, &cors, "OPTIONS", "/", None);
        assert_eq!(response.status, 204);
        assert!(response
            .headers
            .iter()
            .any(|(name, value)| name == "Access-Control-Allow-Origin" && value == "*"));
    }

    #[test]
    fn head_has_no_body_and_unknown_method_is_rejected() {
        let dir = tmpdir("head");
        fs::write(dir.join("a.txt"), "hello").unwrap();
        let response = handle_request(&dir, &settings(), "HEAD", "/a.txt", None);
        assert_eq!(response.status, 200);
        assert!(response.body.is_empty());

        let response = handle_request(&dir, &settings(), "POST", "/a.txt", None);
        assert_eq!(response.status, 405);
    }

    #[test]
    fn server_serves_over_tcp() {
        let dir = tmpdir("tcp");
        fs::write(dir.join("index.html"), "<h1>Hello</h1>").unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let handle = thread::spawn(move || {
            if let Some(request) = server.incoming_requests().next() {
                let response = handle_request(
                    &root,
                    &ServeSettings {
                        index: "index.html".to_string(),
                        spa: false,
                        cors: false,
                    },
                    request.method().as_str(),
                    request.url(),
                    None,
                );
                let _ = send_response(request, response);
            }
        });
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        use std::io::{Read, Write};
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        handle.join().unwrap();
        assert!(response.contains("200 OK"));
        assert!(response.contains("<h1>Hello</h1>"));
    }
}
