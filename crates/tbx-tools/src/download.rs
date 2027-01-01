use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context as _};
use clap::Args;
use rayon::prelude::*;
use tbx_core::{json_error, json_ok, progress_bar, Context, Tool};

const USER_AGENT: &str = concat!("tbx/", env!("CARGO_PKG_VERSION"));

#[derive(Args, Debug, Clone)]
pub struct DownloadArgs {
    /// URLs to download
    #[arg(required = true)]
    pub urls: Vec<String>,

    /// Destination directory
    #[arg(short, long, value_name = "DIR", default_value = ".")]
    pub output: PathBuf,

    /// Number of parallel downloads
    #[arg(short = 'j', long, default_value_t = 4)]
    pub parallel: usize,

    /// Restart files from zero instead of resuming existing bytes
    #[arg(long)]
    pub overwrite: bool,
}

pub struct DownloadTool {
    pub args: DownloadArgs,
}

impl Tool for DownloadTool {
    fn name(&self) -> &'static str {
        "download"
    }

    fn description(&self) -> &'static str {
        "Download files in parallel with range resume"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        if self.args.parallel == 0 {
            bail!("--parallel must be greater than 0");
        }
        for url in &self.args.urls {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("unsupported URL (expected http:// or https://): {url}");
            }
        }

        let jobs = build_jobs(&self.args.urls, &self.args.output);
        if ctx.dry_run {
            let results = jobs
                .iter()
                .map(|job| DownloadResult {
                    url: job.url.clone(),
                    path: job.target.clone(),
                    bytes: 0,
                    status: "planned",
                    error: None,
                })
                .collect::<Vec<_>>();
            return emit_results(ctx, &results);
        }

        fs::create_dir_all(&self.args.output)
            .with_context(|| format!("failed to create {}", self.args.output.display()))?;
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(120))
            .build();

        let bar = if jobs.len() > 1 && !ctx.quiet {
            let bar = progress_bar(jobs.len() as u64);
            bar.set_message("downloading");
            Some(bar)
        } else {
            None
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(self.args.parallel)
            .build()
            .context("failed to build download thread pool")?;
        let results = pool.install(|| {
            jobs.par_iter()
                .map(|job| {
                    let result = download_one(&agent, job, self.args.overwrite);
                    if let Some(bar) = &bar {
                        bar.inc(1);
                    }
                    result
                })
                .collect::<Vec<_>>()
        });
        if let Some(bar) = bar {
            bar.finish_and_clear();
        }
        emit_results(ctx, &results)
    }
}

#[derive(Debug, Clone)]
struct DownloadJob {
    url: String,
    target: PathBuf,
}

#[derive(Debug, Clone)]
struct DownloadResult {
    url: String,
    path: PathBuf,
    bytes: u64,
    status: &'static str,
    error: Option<String>,
}

fn build_jobs(urls: &[String], output: &Path) -> Vec<DownloadJob> {
    let mut reserved = HashSet::new();
    urls.iter()
        .enumerate()
        .map(|(index, url)| {
            let base = file_name_from_url(url).unwrap_or_else(|| format!("download-{}", index + 1));
            let mut name = base.clone();
            let mut suffix = 1u64;
            while !reserved.insert(name.to_ascii_lowercase()) {
                name = with_suffix(&base, suffix);
                suffix += 1;
            }
            DownloadJob {
                url: url.clone(),
                target: output.join(name),
            }
        })
        .collect()
}

fn with_suffix(name: &str, suffix: u64) -> String {
    let path = Path::new(name);
    match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) => format!(
            "{}-{}.{}",
            stem.to_string_lossy(),
            suffix,
            ext.to_string_lossy()
        ),
        _ => format!("{name}-{suffix}"),
    }
}

fn file_name_from_url(url: &str) -> Option<String> {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let without_scheme = without_query
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(without_query);
    let path = without_scheme.split_once('/').map(|(_, path)| path)?;
    let segment = path.trim_end_matches('/').rsplit('/').next()?;
    if segment.is_empty() {
        return None;
    }
    let decoded = percent_decode(segment);
    let sanitized = sanitize_file_name(&decoded);
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        None
    } else {
        Some(sanitized)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((high << 4) | low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn sanitize_file_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches(['.', ' '])
        .to_string()
}

fn download_one(agent: &ureq::Agent, job: &DownloadJob, overwrite: bool) -> DownloadResult {
    match try_download(agent, job, overwrite) {
        Ok(result) => result,
        Err(error) => DownloadResult {
            url: job.url.clone(),
            path: job.target.clone(),
            bytes: 0,
            status: "error",
            error: Some(format!("{error:#}")),
        },
    }
}

fn try_download(
    agent: &ureq::Agent,
    job: &DownloadJob,
    overwrite: bool,
) -> anyhow::Result<DownloadResult> {
    let existing = if overwrite {
        0
    } else {
        match fs::metadata(&job.target) {
            Ok(metadata) if metadata.is_file() => metadata.len(),
            Ok(_) => bail!("target is not a regular file: {}", job.target.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to inspect {}", job.target.display()))
            }
        }
    };

    let mut request = agent.get(&job.url).set("User-Agent", USER_AGENT);
    if existing > 0 && !overwrite {
        request = request.set("Range", &format!("bytes={existing}-"));
    }
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(416, _)) if existing > 0 => {
            return Ok(DownloadResult {
                url: job.url.clone(),
                path: job.target.clone(),
                bytes: existing,
                status: "skipped",
                error: None,
            })
        }
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            bail!("HTTP {code}: {}", body.trim())
        }
        Err(error) => return Err(error.into()),
    };

    let status = response.status();
    let append = status == 206 && existing > 0 && !overwrite;
    let expected = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());
    let mut reader = response.into_reader();
    let file = if append {
        OpenOptions::new().append(true).open(&job.target)
    } else {
        File::create(&job.target)
    }
    .with_context(|| format!("failed to open {}", job.target.display()))?;
    let mut writer = BufWriter::new(file);
    let copied = std::io::copy(&mut reader, &mut writer)
        .with_context(|| format!("failed while writing {}", job.target.display()))?;
    writer
        .flush()
        .with_context(|| format!("failed to flush {}", job.target.display()))?;
    if let Some(expected) = expected {
        if copied != expected {
            bail!("incomplete download: got {copied} of {expected} bytes");
        }
    }
    Ok(DownloadResult {
        url: job.url.clone(),
        path: job.target.clone(),
        bytes: if append { existing + copied } else { copied },
        status: if append { "resumed" } else { "downloaded" },
        error: None,
    })
}

fn result_json(result: &DownloadResult) -> serde_json::Value {
    if let Some(error) = &result.error {
        serde_json::json!({
            "url": result.url,
            "path": result.path.to_string_lossy(),
            "status": result.status,
            "error": error,
        })
    } else {
        serde_json::json!({
            "url": result.url,
            "path": result.path.to_string_lossy(),
            "bytes": result.bytes,
            "status": result.status,
        })
    }
}

fn emit_results(ctx: &Context, results: &[DownloadResult]) -> anyhow::Result<()> {
    let mut errors = 0usize;
    for result in results {
        if ctx.json {
            let value = result_json(result);
            if let Some(error) = &result.error {
                json_error(&value, error);
                errors += 1;
            } else {
                json_ok(&value);
            }
        } else if let Some(error) = &result.error {
            errors += 1;
            eprintln!("[error] {}: {error}", result.url);
        } else if result.status == "planned" {
            ctx.say(&format!(
                "[dry-run] {} -> {}",
                result.url,
                result.path.display()
            ));
        } else {
            ctx.say(&format!(
                "[{}] {} -> {} ({} bytes)",
                result.status,
                result.url,
                result.path.display(),
                result.bytes
            ));
        }
    }

    if !ctx.json && !ctx.quiet {
        let downloaded = results
            .iter()
            .filter(|result| result.status == "downloaded")
            .count();
        let resumed = results
            .iter()
            .filter(|result| result.status == "resumed")
            .count();
        let skipped = results
            .iter()
            .filter(|result| result.status == "skipped")
            .count();
        let planned = results
            .iter()
            .filter(|result| result.status == "planned")
            .count();
        if planned > 0 {
            ctx.say(&format!("{planned} file(s) would be downloaded."));
        } else {
            ctx.say(&format!(
                "Downloaded {downloaded}, resumed {resumed}, skipped {skipped}, {errors} error(s)."
            ));
        }
    }

    if errors > 0 && !ctx.continue_on_error_flag() {
        bail!("{errors} download(s) failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    fn serve(routes: Vec<(&'static str, &'static [u8])>, ranges: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for _ in 0..routes.len() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let mut range_start = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range:") {
                        if let Some(start) = value.trim().strip_prefix("bytes=") {
                            if let Some((start, _)) = start.split_once('-') {
                                range_start = start.parse::<usize>().ok();
                            }
                        }
                    }
                }
                let body = routes
                    .iter()
                    .find(|(route, _)| *route == path)
                    .map(|(_, body)| *body)
                    .unwrap_or(b"not found");
                if ranges {
                    if let Some(start) = range_start {
                        let start = start.min(body.len());
                        let remaining = &body[start..];
                        write!(
                            stream,
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            remaining.len(),
                            start,
                            body.len().saturating_sub(1),
                            body.len()
                        )
                        .unwrap();
                        stream.write_all(remaining).unwrap();
                        continue;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        format!("http://{address}")
    }

    fn args(urls: Vec<String>, output: PathBuf) -> DownloadArgs {
        DownloadArgs {
            urls,
            output,
            parallel: 2,
            overwrite: false,
        }
    }

    #[test]
    fn downloads_a_file() {
        let dir = tmpdir("download-basic");
        let base = serve(vec![("/a.bin", b"hello")], true);
        let args = args(vec![format!("{base}/a.bin")], dir.clone());
        DownloadTool { args }.run(&test_ctx()).unwrap();
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"hello");
    }

    #[test]
    fn resumes_an_existing_partial_file() {
        let dir = tmpdir("download-resume");
        fs::write(dir.join("a.bin"), b"he").unwrap();
        let base = serve(vec![("/a.bin", b"hello")], true);
        let args = args(vec![format!("{base}/a.bin")], dir.clone());
        DownloadTool { args }.run(&test_ctx()).unwrap();
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"hello");
    }

    #[test]
    fn parallel_downloads_distinct_files() {
        let dir = tmpdir("download-parallel");
        let base = serve(vec![("/a.bin", b"aaa"), ("/b.bin", b"bbb")], true);
        let args = args(
            vec![format!("{base}/a.bin"), format!("{base}/b.bin")],
            dir.clone(),
        );
        DownloadTool { args }.run(&test_ctx()).unwrap();
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"aaa");
        assert_eq!(fs::read(dir.join("b.bin")).unwrap(), b"bbb");
    }

    #[test]
    fn dry_run_does_not_touch_disk_or_network() {
        let dir = tmpdir("download-dry-run");
        let target = dir.join("unused");
        let args = args(
            vec!["http://127.0.0.1:1/nope.bin".to_string()],
            target.clone(),
        );
        let mut ctx = test_ctx();
        ctx.dry_run = true;
        DownloadTool { args }.run(&ctx).unwrap();
        assert!(!target.exists());
    }

    #[test]
    fn derives_safe_unique_file_names() {
        assert_eq!(
            file_name_from_url("http://example.com/a%20b.zip?token=1").as_deref(),
            Some("a b.zip")
        );
        assert_eq!(file_name_from_url("http://example.com/").as_deref(), None);
        let dir = Path::new("/tmp");
        let jobs = build_jobs(
            &[
                "http://a.example/x.zip".to_string(),
                "http://b.example/x.zip".to_string(),
            ],
            dir,
        );
        assert_eq!(jobs[0].target, dir.join("x.zip"));
        assert_eq!(jobs[1].target, dir.join("x-1.zip"));
    }

    #[test]
    fn json_result_is_valid() {
        let result = DownloadResult {
            url: "http://example.com/a".to_string(),
            path: PathBuf::from("/tmp/a"),
            bytes: 5,
            status: "downloaded",
            error: None,
        };
        let value = result_json(&result);
        assert_eq!(value["status"], "downloaded");
        assert_eq!(value["bytes"], 5);
        let parsed: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&value).unwrap()).unwrap();
        assert_eq!(parsed["url"], "http://example.com/a");
    }

    #[test]
    fn error_result_json_is_valid() {
        let result = DownloadResult {
            url: "http://example.com/a".to_string(),
            path: PathBuf::from("/tmp/a"),
            bytes: 0,
            status: "error",
            error: Some("HTTP 404".to_string()),
        };
        let value = result_json(&result);
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], "HTTP 404");
    }
}
