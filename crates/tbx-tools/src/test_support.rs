//! Shared helpers for unit tests that exercise AI tools.

use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use tbx_ai_core::{AiClient, AiConfig, Provider};
use tbx_core::Context;

pub(crate) fn tmpdir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("tbx-{name}-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(crate) fn test_ctx() -> Context {
    Context {
        dry_run: false,
        quiet: true,
        verbose: false,
        json: false,
        continue_on_error: false,
    }
}

pub(crate) fn write_test_image(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0]))
        .save(path)
        .unwrap();
}

pub(crate) fn test_client(base_url: String) -> AiClient {
    AiClient::new(AiConfig {
        provider: Provider::Ollama,
        model: "test-model".to_string(),
        base_url,
        api_key: None,
        timeout: Duration::from_secs(5),
    })
    .unwrap()
}

/// Serve a sequence of Ollama `/api/chat` responses, one per request.
pub(crate) fn mock_ollama_sequence(contents: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let _ = thread::spawn(move || {
        for content in contents {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                break;
            }
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    break;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut body);
            let response = json!({
                "message": {"role": "assistant", "content": content}
            })
            .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            );
        }
    });
    base_url
}
