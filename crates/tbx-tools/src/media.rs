//! `tbx media` — fetch videos, audio, and subtitles with yt-dlp.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand};
use serde_json::json;

use tbx_core::{json_error, json_ok, Context, Tool};

use crate::util;

const YTDLP_INSTALL_HINT: &str =
    "install it with `pipx install yt-dlp` (or use your package manager)";

// ---------------------------------------------------------------------------
// CLI arguments
// ---------------------------------------------------------------------------

/// Arguments for `tbx media fetch`.
#[derive(Args, Debug, Clone)]
pub struct MediaFetchArgs {
    /// URLs to download (http:// or https://)
    #[arg(required = true, value_name = "URL")]
    pub urls: Vec<String>,

    /// Output directory (default: current directory)
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<PathBuf>,

    /// Extract audio only (mp3)
    #[arg(long)]
    pub audio_only: bool,

    /// yt-dlp format selector (e.g. "bv*+ba/b")
    #[arg(long, value_name = "FORMAT")]
    pub format: Option<String>,

    /// Write subtitles for the downloaded media
    #[arg(long, visible_alias = "write-subs")]
    pub subtitles: bool,

    /// Subtitle languages (e.g. "en,fr"); requires --subtitles/--write-subs
    #[arg(long, value_name = "LANGS")]
    pub sub_langs: Option<String>,

    /// Download playlists (default)
    #[arg(long, action = clap::ArgAction::SetTrue, overrides_with = "no_playlist")]
    pub playlist: bool,

    /// Download a single video even for playlist URLs
    #[arg(
        long = "no-playlist",
        action = clap::ArgAction::SetTrue,
        overrides_with = "playlist"
    )]
    pub no_playlist: bool,

    /// Netscape-format cookies file for authenticated downloads
    #[arg(long, value_name = "FILE")]
    pub cookies: Option<PathBuf>,

    /// yt-dlp binary (default: yt-dlp on PATH; override with TBX_YTDLP_BIN)
    #[arg(long, env = "TBX_YTDLP_BIN", value_name = "BIN")]
    pub yt_dlp_bin: Option<String>,

    /// Run yt-dlp and download (preview otherwise)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite existing files (passes --force-overwrites to yt-dlp)
    #[arg(long)]
    pub overwrite: bool,
}

/// `tbx media` subcommands.
#[derive(Subcommand, Debug)]
pub enum MediaCmd {
    /// Download videos, audio, or subtitles with yt-dlp
    Fetch(MediaFetchArgs),
}

/// Tool implementation for `tbx media`.
#[derive(Debug, Args)]
pub struct MediaTool {
    #[command(subcommand)]
    pub cmd: MediaCmd,
}

impl Tool for MediaTool {
    fn name(&self) -> &'static str {
        "media"
    }

    fn description(&self) -> &'static str {
        "Download online media with yt-dlp"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            MediaCmd::Fetch(args) => fetch(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Argument validation and command building
// ---------------------------------------------------------------------------

fn validate_fetch_url(raw: &str) -> Result<String> {
    let url = raw.trim();
    if url.is_empty() {
        bail!("URL cannot be empty");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("invalid URL (whitespace or control characters are not allowed): {raw}");
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        bail!("unsupported URL (expected http:// or https://): {raw}");
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        bail!("unsupported URL scheme '{scheme}' (expected http:// or https://): {raw}");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if host.is_empty() {
        bail!("invalid URL (missing host): {raw}");
    }
    Ok(url.to_string())
}

fn media_output_dir(args: &MediaFetchArgs) -> PathBuf {
    args.output.clone().unwrap_or_else(|| PathBuf::from("."))
}

fn output_template(output_dir: &Path) -> String {
    output_dir
        .join("%(title)s.%(ext)s")
        .to_string_lossy()
        .into_owned()
}

fn build_ytdlp_args(args: &MediaFetchArgs, urls: &[String], output_dir: &Path) -> Vec<String> {
    let mut argv = Vec::new();
    if args.no_playlist {
        argv.push("--no-playlist".to_string());
    }
    if args.overwrite {
        argv.push("--force-overwrites".to_string());
    }
    argv.push("-o".to_string());
    argv.push(output_template(output_dir));
    if args.audio_only {
        argv.push("--extract-audio".to_string());
        argv.push("--audio-format".to_string());
        argv.push("mp3".to_string());
        argv.push("--audio-quality".to_string());
        argv.push("0".to_string());
    }
    if args.subtitles {
        argv.push("--write-subs".to_string());
        if let Some(langs) = &args.sub_langs {
            argv.push("--sub-langs".to_string());
            argv.push(langs.trim().to_string());
        }
    }
    if let Some(format) = &args.format {
        argv.push("--format".to_string());
        argv.push(format.trim().to_string());
    }
    if let Some(cookies) = &args.cookies {
        argv.push("--cookies".to_string());
        argv.push(cookies.to_string_lossy().into_owned());
    }
    argv.extend(urls.iter().cloned());
    argv
}

fn resolve_ytdlp_binary(explicit: Option<&str>) -> Result<PathBuf> {
    if let Some(value) = explicit {
        let value = value.trim();
        if value.is_empty() {
            bail!("--yt-dlp-bin cannot be empty");
        }
        let path = PathBuf::from(value);
        if value.contains('/') || value.contains(std::path::MAIN_SEPARATOR) {
            if path.is_file() {
                return Ok(path);
            }
            bail!(
                "yt-dlp binary not found: {} ({YTDLP_INSTALL_HINT}, or pass a valid --yt-dlp-bin/TBX_YTDLP_BIN)",
                path.display()
            );
        }
        if let Some(found) = util::which(value) {
            return Ok(found);
        }
        bail!(
            "yt-dlp binary not found: {value} ({YTDLP_INSTALL_HINT}, or pass --yt-dlp-bin/TBX_YTDLP_BIN)"
        );
    }
    if let Some(found) = util::which("yt-dlp") {
        return Ok(found);
    }
    bail!("yt-dlp not found ({YTDLP_INSTALL_HINT}, or pass --yt-dlp-bin/TBX_YTDLP_BIN)");
}

// ---------------------------------------------------------------------------
// Human-readable command rendering
// ---------------------------------------------------------------------------

fn display_command(binary: &Path, argv: &[String]) -> String {
    let mut parts = Vec::with_capacity(argv.len() + 1);
    parts.push(display_arg(&binary.to_string_lossy()));
    parts.extend(argv.iter().map(|arg| display_arg(arg)));
    parts.join(" ")
}

fn display_arg(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./,:@%+=~".contains(ch));
    if safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    text.chars().skip(count - limit).collect()
}

// ---------------------------------------------------------------------------
// Command execution
// ---------------------------------------------------------------------------

fn fetch(args: &MediaFetchArgs, ctx: &Context) -> Result<()> {
    if args.urls.is_empty() {
        bail!("at least one URL is required");
    }
    let urls = args
        .urls
        .iter()
        .map(|url| validate_fetch_url(url))
        .collect::<Result<Vec<_>>>()?;

    if let Some(sub_langs) = &args.sub_langs {
        if sub_langs.trim().is_empty() {
            bail!("--sub-langs cannot be empty");
        }
        if !args.subtitles {
            bail!("--sub-langs requires --subtitles (or --write-subs)");
        }
    }
    if let Some(format) = &args.format {
        if format.trim().is_empty() {
            bail!("--format cannot be empty");
        }
    }
    if let Some(output) = &args.output {
        if output.as_os_str().is_empty() {
            bail!("--output cannot be empty");
        }
    }
    let output_dir = media_output_dir(args);
    if output_dir.exists() && !output_dir.is_dir() {
        bail!("output path is not a directory: {}", output_dir.display());
    }
    if let Some(cookies) = &args.cookies {
        if !cookies.is_file() {
            bail!(
                "cookies file not found: {} (pass a Netscape-format cookies file with --cookies)",
                cookies.display()
            );
        }
    }

    let binary = match resolve_ytdlp_binary(args.yt_dlp_bin.as_deref()) {
        Ok(binary) => binary,
        Err(error) => {
            if ctx.json {
                json_error(
                    &json!({"status": "error", "urls": &urls, "error": error.to_string()}),
                    &error.to_string(),
                );
            }
            return Err(error);
        }
    };
    let argv = build_ytdlp_args(args, &urls, &output_dir);
    let template = output_template(&output_dir);
    let command = display_command(&binary, &argv);
    let will_execute = args.apply && !ctx.dry_run;

    if !will_execute {
        if ctx.dry_run && args.apply && !ctx.quiet && !ctx.json {
            ctx.say("--apply is ignored because --dry-run is active; nothing will be downloaded.");
        }
        if ctx.json {
            json_ok(&json!({
                "status": "planned",
                "urls": &urls,
                "destination": output_dir.to_string_lossy(),
                "output_template": template,
                "argv": &argv,
                "command": command,
                "apply": false,
                "dry_run": ctx.dry_run,
            }));
        } else if !ctx.quiet {
            ctx.say(&format!("[planned] {command}"));
            ctx.say(&format!("[planned] destination: {}", output_dir.display()));
            ctx.say("Preview only: no files were downloaded. Use --apply to run yt-dlp.");
        }
        return Ok(());
    }

    fs::create_dir_all(&output_dir)
        .with_context(|| format!("failed to create output directory {}", output_dir.display()))?;

    let output = match Command::new(&binary).args(&argv).output() {
        Ok(output) => output,
        Err(error) => {
            let message = format!("failed to run yt-dlp ({}): {error}", binary.display());
            if ctx.json {
                json_error(
                    &json!({"status": "error", "urls": &urls, "error": message}),
                    &message,
                );
            }
            return Err(anyhow!(message));
        }
    };

    // Keep stdout clean for the JSONL envelope: in JSON mode all child output
    // is sent to stderr. In quiet human mode it is suppressed.
    if ctx.json {
        if !output.stdout.is_empty() {
            let _ = std::io::stderr().write_all(&output.stdout);
        }
        if !output.stderr.is_empty() {
            let _ = std::io::stderr().write_all(&output.stderr);
        }
    } else if !ctx.quiet {
        if !output.stdout.is_empty() {
            let _ = std::io::stdout().write_all(&output.stdout);
        }
        if !output.stderr.is_empty() {
            let _ = std::io::stderr().write_all(&output.stderr);
        }
    }

    if !output.status.success() {
        let mut message = match output.status.code() {
            Some(code) => format!("yt-dlp failed with exit code {code}"),
            None => format!("yt-dlp failed with {}", output.status),
        };
        let stderr_tail = tail_chars(&String::from_utf8_lossy(&output.stderr), 1_000);
        let stderr_tail = stderr_tail.trim();
        if !stderr_tail.is_empty() {
            message.push_str(": ");
            message.push_str(stderr_tail);
        }
        if ctx.json {
            json_error(
                &json!({
                    "status": "error",
                    "urls": &urls,
                    "destination": output_dir.to_string_lossy(),
                    "argv": &argv,
                    "command": command,
                    "error": message,
                }),
                &message,
            );
        }
        bail!("{message}");
    }

    if ctx.json {
        json_ok(&json!({
            "status": "fetched",
            "urls": &urls,
            "destination": output_dir.to_string_lossy(),
            "output_template": template,
            "argv": &argv,
            "command": command,
        }));
    } else if !ctx.quiet {
        ctx.say(&format!(
            "[fetched] {} URL(s) -> {}",
            urls.len(),
            output_dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser as _;

    use super::*;
    use crate::test_support::{test_ctx, tmpdir};

    #[derive(clap::Parser, Debug)]
    struct FetchCli {
        #[command(flatten)]
        args: MediaFetchArgs,
    }

    fn fetch_args(urls: &[&str]) -> MediaFetchArgs {
        MediaFetchArgs {
            urls: urls.iter().map(|url| url.to_string()).collect(),
            output: None,
            audio_only: false,
            format: None,
            subtitles: false,
            sub_langs: None,
            playlist: false,
            no_playlist: false,
            cookies: None,
            yt_dlp_bin: None,
            apply: false,
            overwrite: false,
        }
    }

    #[test]
    fn fetch_url_validation_accepts_http_and_rejects_other_schemes() {
        assert_eq!(
            validate_fetch_url(" https://example.com/watch?v=1 ").unwrap(),
            "https://example.com/watch?v=1"
        );
        assert_eq!(
            validate_fetch_url("HTTP://example.com").unwrap(),
            "HTTP://example.com"
        );
        for rejected in [
            "",
            "ftp://example.com/file",
            "file:///tmp/video.mp4",
            "example.com/watch",
            "https:///path",
            "https://example.com/a b",
            "javascript:alert(1)",
        ] {
            assert!(
                validate_fetch_url(rejected).is_err(),
                "expected rejection: {rejected:?}"
            );
        }
        let error = validate_fetch_url("ftp://example.com")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ftp"));
        assert!(error.contains("http://"));
    }

    #[test]
    fn arg_builder_builds_expected_command() {
        let dir = Path::new("out");
        let urls = vec![
            "https://example.com/a".to_string(),
            "https://example.com/b".to_string(),
        ];
        let mut args = fetch_args(&["https://example.com/a"]);
        let basic = build_ytdlp_args(&args, &urls, dir);
        assert_eq!(
            basic,
            vec![
                "-o".to_string(),
                dir.join("%(title)s.%(ext)s").to_string_lossy().into_owned(),
                "https://example.com/a".to_string(),
                "https://example.com/b".to_string(),
            ]
        );

        args.audio_only = true;
        args.format = Some("bestvideo+bestaudio/best".to_string());
        args.subtitles = true;
        args.sub_langs = Some("en,fr".to_string());
        args.no_playlist = true;
        args.cookies = Some(PathBuf::from("/tmp/cookies.txt"));
        args.overwrite = true;
        let full = build_ytdlp_args(&args, &urls, dir);
        let expected: Vec<String> = [
            "--no-playlist",
            "--force-overwrites",
            "-o",
            "out/%(title)s.%(ext)s",
            "--extract-audio",
            "--audio-format",
            "mp3",
            "--audio-quality",
            "0",
            "--write-subs",
            "--sub-langs",
            "en,fr",
            "--format",
            "bestvideo+bestaudio/best",
            "--cookies",
            "/tmp/cookies.txt",
            "https://example.com/a",
            "https://example.com/b",
        ]
        .iter()
        .map(|value| value.to_string())
        .collect();
        assert_eq!(
            full.iter()
                .map(|value| value.replace('\\', "/"))
                .collect::<Vec<_>>(),
            expected
        );

        args.no_playlist = false;
        let playlist = build_ytdlp_args(&args, &urls, dir);
        assert!(!playlist.contains(&"--no-playlist".to_string()));

        let defaults = fetch_args(&["https://example.com/a"]);
        assert_eq!(media_output_dir(&defaults), PathBuf::from("."));
        assert_eq!(
            output_template(&media_output_dir(&defaults)),
            Path::new(".").join("%(title)s.%(ext)s").to_string_lossy()
        );
    }

    #[test]
    fn display_command_quotes_shell_metacharacters() {
        let argv = vec![
            "--no-playlist".to_string(),
            "-o".to_string(),
            "out dir/%(title)s.%(ext)s".to_string(),
            "https://example.com/watch?a=1&b=2".to_string(),
            "it's".to_string(),
        ];
        let command = display_command(Path::new("/usr/bin/yt-dlp"), &argv);
        assert!(command.starts_with("/usr/bin/yt-dlp --no-playlist -o "));
        assert!(command.contains("'out dir/%(title)s.%(ext)s'"));
        assert!(command.contains("'https://example.com/watch?a=1&b=2'"));
        assert!(command.contains("'it'\\''s'"));
    }

    #[test]
    fn playlist_flags_and_subtitle_alias_parse() {
        let parsed =
            FetchCli::try_parse_from(["fetch", "--no-playlist", "https://example.com/v"]).unwrap();
        assert!(parsed.args.no_playlist);
        assert!(!parsed.args.playlist);

        let parsed = FetchCli::try_parse_from([
            "fetch",
            "--no-playlist",
            "--playlist",
            "https://example.com/v",
        ])
        .unwrap();
        assert!(!parsed.args.no_playlist);

        let parsed = FetchCli::try_parse_from([
            "fetch",
            "--playlist",
            "--no-playlist",
            "https://example.com/v",
        ])
        .unwrap();
        assert!(parsed.args.no_playlist);

        let parsed = FetchCli::try_parse_from([
            "fetch",
            "--write-subs",
            "--sub-langs",
            "en",
            "https://example.com/v",
        ])
        .unwrap();
        assert!(parsed.args.subtitles);
        assert_eq!(parsed.args.sub_langs.as_deref(), Some("en"));
        assert!(!parsed.args.apply);

        let error = FetchCli::try_parse_from(["fetch"]).unwrap_err();
        assert!(error.to_string().contains("URL"));
    }

    #[test]
    fn fetch_validation_errors_are_clear() {
        let dir = tmpdir("media-validation");

        let args = fetch_args(&[]);
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("at least one URL"));

        let mut args = fetch_args(&["https://example.com/video"]);
        args.sub_langs = Some("en".to_string());
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("--sub-langs requires --subtitles"));

        let mut args = fetch_args(&["https://example.com/video"]);
        args.sub_langs = Some("   ".to_string());
        args.subtitles = true;
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("--sub-langs cannot be empty"));

        let mut args = fetch_args(&["https://example.com/video"]);
        args.format = Some(" ".to_string());
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("--format cannot be empty"));

        let not_a_dir = dir.join("not-a-dir");
        fs::write(&not_a_dir, b"file").unwrap();
        let mut args = fetch_args(&["https://example.com/video"]);
        args.output = Some(not_a_dir);
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("output path is not a directory"));

        let mut args = fetch_args(&["https://example.com/video"]);
        args.cookies = Some(dir.join("missing-cookies.txt"));
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("cookies file not found"));
    }

    #[test]
    fn missing_ytdlp_binary_reports_install_hint() {
        let dir = tmpdir("media-missing-ytdlp");
        let mut args = fetch_args(&["https://example.com/video"]);
        args.output = Some(dir.join("out"));
        args.yt_dlp_bin = Some(dir.join("missing-yt-dlp").to_string_lossy().into_owned());
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("yt-dlp binary not found"));
        assert!(error.contains("pipx install yt-dlp"));
        assert!(!dir.join("out").exists());

        let mut args = fetch_args(&["https://example.com/video"]);
        args.yt_dlp_bin = Some("tbx-definitely-not-a-real-ytdlp-binary".to_string());
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("yt-dlp binary not found"));
        assert!(error.contains("pipx install yt-dlp"));
    }

    #[cfg(unix)]
    fn write_fake_ytdlp(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(name);
        fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    fn preview_and_dry_run_do_not_execute_ytdlp() {
        let dir = tmpdir("media-preview");
        let marker = dir.join("ran.marker");
        let script = write_fake_ytdlp(
            &dir,
            "fake-yt-dlp",
            &format!("touch '{}'", marker.display()),
        );
        let out = dir.join("downloads");
        let mut args = fetch_args(&["https://example.com/video"]);
        args.output = Some(out.clone());
        args.yt_dlp_bin = Some(script.to_string_lossy().into_owned());
        args.no_playlist = true;

        MediaTool {
            cmd: MediaCmd::Fetch(args.clone()),
        }
        .run(&test_ctx())
        .unwrap();
        assert!(!marker.exists(), "preview must not run yt-dlp");
        assert!(
            !out.exists(),
            "preview must not create the output directory"
        );

        let mut ctx = test_ctx();
        ctx.dry_run = true;
        args.apply = true;
        MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&ctx)
        .unwrap();
        assert!(!marker.exists(), "dry-run must win over --apply");
        assert!(
            !out.exists(),
            "dry-run must not create the output directory"
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_runs_ytdlp_with_expected_arguments() {
        let dir = tmpdir("media-apply");
        let log = dir.join("argv.log");
        let script = write_fake_ytdlp(
            &dir,
            "fake-yt-dlp",
            &format!("printf '%s\\n' \"$@\" > '{}'", log.display()),
        );
        let out = dir.join("downloads");
        let cookies = dir.join("cookies.txt");
        fs::write(&cookies, b"# Netscape HTTP Cookie File\n").unwrap();
        let mut args = fetch_args(&["https://example.com/watch?v=1"]);
        args.output = Some(out.clone());
        args.yt_dlp_bin = Some(script.to_string_lossy().into_owned());
        args.audio_only = true;
        args.format = Some("bestvideo+bestaudio/best".to_string());
        args.subtitles = true;
        args.sub_langs = Some("en,fr".to_string());
        args.no_playlist = true;
        args.cookies = Some(cookies.clone());
        args.overwrite = true;
        args.apply = true;
        let urls = vec!["https://example.com/watch?v=1".to_string()];
        let expected = build_ytdlp_args(&args, &urls, &out);

        MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap();
        assert!(out.is_dir());
        let logged: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| line.to_string())
            .collect();
        assert_eq!(logged, expected);
    }

    #[cfg(unix)]
    #[test]
    fn apply_propagates_ytdlp_failure() {
        let dir = tmpdir("media-failure");
        let script = write_fake_ytdlp(&dir, "fake-yt-dlp", "echo 'boom' >&2; exit 3");
        let out = dir.join("downloads");
        let mut args = fetch_args(&["https://example.com/video"]);
        args.output = Some(out.clone());
        args.yt_dlp_bin = Some(script.to_string_lossy().into_owned());
        args.apply = true;
        let error = MediaTool {
            cmd: MediaCmd::Fetch(args),
        }
        .run(&test_ctx())
        .unwrap_err()
        .to_string();
        assert!(error.contains("yt-dlp failed with exit code 3"));
        assert!(error.contains("boom"));
        assert!(out.is_dir());
    }
}
