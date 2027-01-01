//! `tbx web` — capture screenshots with an external headless browser and
//! check the links on a web page.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};
use regex::Regex;
use serde_json::{json, Value};

use tbx_core::json::emit_json;
use tbx_core::{json_error, json_ok, Context, Tool};

use crate::util;

/// Error shown when `--full-page` or `--selector` is requested but the
/// Playwright CLI is not available. The Chromium headless CLI alone cannot
/// capture beyond the viewport or wait for a DOM selector, so those flags
/// must not be silently ignored.
const PLAYWRIGHT_REQUIRED_MESSAGE: &str = "--full-page and --selector require the Playwright CLI backend, but `playwright` was not found on PATH; install it (`npm install -g playwright`, then `playwright install chromium`) or drop --full-page/--selector (the Chromium CLI backend captures only the configured viewport)";

const LINKCHECK_USER_AGENT: &str = "tbx-linkcheck/0.1";
const MAX_LINKCHECK_BODY_BYTES: u64 = 512 * 1024;

const BROWSER_CANDIDATES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "chrome",
    "microsoft-edge",
    "microsoft-edge-stable",
    "msedge",
    "edge",
];

// ---------------------------------------------------------------------------
// CLI arguments
// ---------------------------------------------------------------------------

#[derive(Subcommand, Debug)]
pub enum WebCmd {
    /// Capture a screenshot of a web page
    #[command(
        long_about = "Capture a screenshot of a web page with an external headless browser.\n\n\
        Examples:\n  \
        tbx web screenshot https://example.com -o page.png --apply\n  \
        tbx web screenshot https://example.com -o page.pdf --apply\n  \
        tbx web screenshot https://example.com -o full.png --full-page --apply\n  \
        tbx web screenshot https://example.com -o card.png --selector '#app' --apply\n\n\
        Basic PNG/PDF capture uses a Chromium-based browser (Chromium, Chrome, Edge) \
        through its headless CLI. --full-page and --selector require the Playwright \
        CLI (`playwright`) to be installed; otherwise the command fails with an \
        explanation instead of ignoring those flags. Without --apply the planned \
        browser command is shown and nothing is captured. PDF output already \
        captures the full page; combining it with --full-page or --selector is \
        rejected."
    )]
    Screenshot(WebScreenshotArgs),
    /// Check the links on a web page
    #[command(long_about = "Check the HTTP status of links on a web page.\n\n\
        Examples:\n  \
        tbx web linkcheck https://example.com\n  \
        tbx web linkcheck https://example.com --same-domain --anchors\n  \
        tbx web linkcheck https://example.com --json\n\n\
        Links are extracted from href attributes, resolved against the page URL, \
        deduplicated, and fetched with GET. HTTP errors and transport failures are \
        reported as broken. With --anchors, #fragments are verified against id/name \
        attributes in the target HTML. The command exits non-zero when any link is \
        broken.")]
    Linkcheck(WebLinkcheckArgs),
}

/// Arguments for `tbx web screenshot`.
#[derive(Args, Debug, Clone)]
pub struct WebScreenshotArgs {
    /// Page URL (http:// or https://)
    #[arg(value_name = "URL")]
    pub url: String,

    /// Output file (PNG or PDF)
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Screenshot format (default: inferred from the output extension, else png)
    #[arg(long, value_enum)]
    pub format: Option<ScreenshotFormat>,

    /// Capture the full page (requires the Playwright CLI backend)
    #[arg(long)]
    pub full_page: bool,

    /// Viewport width in pixels
    #[arg(long, default_value_t = 1280, value_name = "PIXELS")]
    pub width: u32,

    /// Viewport height in pixels
    #[arg(long, default_value_t = 800, value_name = "PIXELS")]
    pub height: u32,

    /// Wait time in milliseconds
    #[arg(long, default_value_t = 500, value_name = "MILLISECONDS")]
    pub wait: u64,

    /// Wait for a CSS selector before capturing (requires the Playwright CLI backend)
    #[arg(long, value_name = "SELECTOR")]
    pub selector: Option<String>,

    /// Browser name or executable path (default: auto-detect Chromium/Chrome/Edge)
    #[arg(long, env = "TBX_CHROME_BIN", value_name = "PATH")]
    pub browser: Option<String>,

    /// Run the browser and write the screenshot (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Replace an existing output file
    #[arg(long)]
    pub overwrite: bool,
}

/// Screenshot output format.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenshotFormat {
    Png,
    Pdf,
}

/// Arguments for `tbx web linkcheck`.
#[derive(Args, Debug, Clone)]
pub struct WebLinkcheckArgs {
    /// Page URL to check (http:// or https://)
    #[arg(value_name = "URL")]
    pub url: String,

    /// Per-request timeout in seconds
    #[arg(long, default_value_t = 10.0, value_name = "SECONDS")]
    pub timeout: f64,

    /// Maximum number of unique links to check
    #[arg(long, default_value_t = 100, value_name = "N")]
    pub max_links: usize,

    /// Only check links whose host matches the page host
    #[arg(long)]
    pub same_domain: bool,

    /// Verify #fragment anchors in addition to HTTP status
    #[arg(long)]
    pub anchors: bool,
}

/// `tbx web` command group.
#[derive(Args, Debug)]
pub struct WebTool {
    #[command(subcommand)]
    pub cmd: WebCmd,
}

impl Tool for WebTool {
    fn name(&self) -> &'static str {
        "web"
    }

    fn description(&self) -> &'static str {
        "Capture screenshots and check web links"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            WebCmd::Screenshot(args) => screenshot(args, ctx),
            WebCmd::Linkcheck(args) => linkcheck(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn validate_http_url(raw: &str) -> Result<String> {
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

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn display_command(program: &Path, argv: &[String]) -> String {
    let mut parts = Vec::with_capacity(argv.len() + 1);
    parts.push(display_arg(&program.to_string_lossy()));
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
// Screenshot: argument validation and command planning
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenshotBackend {
    Chromium,
    Playwright,
}

impl ScreenshotBackend {
    fn label(self) -> &'static str {
        match self {
            ScreenshotBackend::Chromium => "chromium",
            ScreenshotBackend::Playwright => "playwright",
        }
    }
}

fn format_label(format: ScreenshotFormat) -> &'static str {
    match format {
        ScreenshotFormat::Png => "png",
        ScreenshotFormat::Pdf => "pdf",
    }
}

fn inferred_format(path: &Path) -> Option<ScreenshotFormat> {
    let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(ScreenshotFormat::Png),
        "pdf" => Some(ScreenshotFormat::Pdf),
        _ => None,
    }
}

fn resolved_format(args: &WebScreenshotArgs) -> Result<ScreenshotFormat> {
    match (args.format, inferred_format(&args.output)) {
        (Some(format), Some(inferred)) if format != inferred => bail!(
            "--format {} does not match the output extension (expected --format {})",
            format_label(format),
            format_label(inferred)
        ),
        (Some(format), _) => Ok(format),
        (None, Some(inferred)) => Ok(inferred),
        (None, None) => Ok(ScreenshotFormat::Png),
    }
}

fn looks_like_path(spec: &str) -> bool {
    spec.contains('/') || spec.contains('\\') || spec.contains(std::path::MAIN_SEPARATOR)
}

/// Map a browser name to Playwright CLI flags. The Playwright backend accepts
/// its own browser names, not arbitrary executable paths.
fn playwright_browser_args(name: &str) -> Option<(&'static str, &'static str)> {
    match name.to_ascii_lowercase().as_str() {
        "chromium" | "chromium-browser" => Some(("--browser", "chromium")),
        "chrome" | "google-chrome" | "google-chrome-stable" => Some(("--channel", "chrome")),
        "edge" | "msedge" | "microsoft-edge" | "microsoft-edge-stable" => {
            Some(("--channel", "msedge"))
        }
        "firefox" => Some(("--browser", "firefox")),
        "webkit" => Some(("--browser", "webkit")),
        _ => None,
    }
}

fn validate_screenshot_common(args: &WebScreenshotArgs) -> Result<(String, ScreenshotFormat)> {
    let url = validate_http_url(&args.url)?;
    if args.width == 0 || args.height == 0 {
        bail!("--width and --height must be at least 1 pixel");
    }
    if let Some(selector) = &args.selector {
        if selector.trim().is_empty() {
            bail!("--selector cannot be empty");
        }
    }
    let format = resolved_format(args)?;
    let needs_playwright = args.full_page || args.selector.is_some();
    if format == ScreenshotFormat::Pdf && args.selector.is_some() {
        bail!("--selector is not supported for PDF screenshots (use PNG output)");
    }
    if format == ScreenshotFormat::Pdf && args.full_page {
        bail!(
            "--full-page is not supported for PDF screenshots; PDF output already captures the full page (remove --full-page)"
        );
    }
    if needs_playwright {
        if let Some(browser) = &args.browser {
            if playwright_browser_args(browser).is_none() {
                bail!(
                    "--browser '{browser}' is not supported with the Playwright backend; use chromium, chrome, msedge, firefox, or webkit (an executable path only works for basic PNG/PDF screenshots)"
                );
            }
        }
    }
    Ok((url, format))
}

fn build_chromium_args(
    args: &WebScreenshotArgs,
    url: &str,
    format: ScreenshotFormat,
    output: &Path,
    user_data_dir: &Path,
) -> Vec<String> {
    let mut argv = vec![
        "--headless=new".to_string(),
        "--disable-gpu".to_string(),
        "--hide-scrollbars".to_string(),
        format!("--user-data-dir={}", user_data_dir.display()),
        format!("--window-size={},{}", args.width, args.height),
    ];
    match format {
        ScreenshotFormat::Png => {
            argv.push(format!("--screenshot={}", output.display()));
            argv.push("--run-all-compositor-stages-before-draw".to_string());
        }
        ScreenshotFormat::Pdf => {
            argv.push(format!("--print-to-pdf={}", output.display()));
            argv.push("--no-pdf-header-footer".to_string());
        }
    }
    argv.push(format!("--virtual-time-budget={}", args.wait));
    argv.push(url.to_string());
    argv
}

fn build_playwright_args(
    args: &WebScreenshotArgs,
    url: &str,
    output: &Path,
) -> Result<Vec<String>> {
    let mut argv = vec!["screenshot".to_string()];
    if args.full_page {
        argv.push("--full-page".to_string());
    }
    if let Some(selector) = &args.selector {
        argv.push("--wait-for-selector".to_string());
        argv.push(selector.clone());
    }
    argv.push("--wait-for-timeout".to_string());
    argv.push(args.wait.to_string());
    argv.push("--viewport-size".to_string());
    argv.push(format!("{},{}", args.width, args.height));
    if let Some(browser) = &args.browser {
        let (flag, value) = playwright_browser_args(browser).ok_or_else(|| {
            anyhow!(
                "--browser '{browser}' is not supported with the Playwright backend; use chromium, chrome, msedge, firefox, or webkit"
            )
        })?;
        argv.push(flag.to_string());
        argv.push(value.to_string());
    }
    argv.push(url.to_string());
    argv.push(output.to_string_lossy().into_owned());
    Ok(argv)
}

fn macos_browser_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

fn resolve_playwright() -> Option<PathBuf> {
    util::which("playwright")
}

fn resolve_browser(args: &WebScreenshotArgs) -> Result<PathBuf> {
    if let Some(spec) = args.browser.as_deref() {
        let spec = spec.trim();
        if spec.is_empty() {
            bail!("--browser cannot be empty");
        }
        if looks_like_path(spec) {
            let path = PathBuf::from(spec);
            if path.is_file() {
                return Ok(path);
            }
            bail!("browser executable not found: {spec} (set TBX_CHROME_BIN or pass --browser <PATH>)");
        }
        let lower = spec.to_ascii_lowercase();
        if matches!(lower.as_str(), "firefox" | "webkit" | "safari") {
            bail!(
                "unsupported browser '{spec}' for screenshot capture; use a Chromium-based browser (chromium, chrome, edge), or use the Playwright backend with --full-page/--selector"
            );
        }
        if let Some(path) = util::which(spec) {
            return Ok(path);
        }
        bail!("browser '{spec}' not found on PATH (set TBX_CHROME_BIN or pass --browser <PATH>)");
    }
    for candidate in BROWSER_CANDIDATES {
        if let Some(path) = util::which(candidate) {
            return Ok(path);
        }
    }
    for path in macos_browser_paths() {
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!(
        "no Chromium-based browser found; install Google Chrome, Chromium, or Microsoft Edge, set TBX_CHROME_BIN, or pass --browser <PATH>"
    )
}

// ---------------------------------------------------------------------------
// Screenshot: preview and execution
// ---------------------------------------------------------------------------

fn screenshot(args: &WebScreenshotArgs, ctx: &Context) -> Result<()> {
    let _ = validate_screenshot_common(args)?;
    let needs_playwright = args.full_page || args.selector.is_some();
    if needs_playwright {
        let playwright =
            resolve_playwright().ok_or_else(|| anyhow!("{}", PLAYWRIGHT_REQUIRED_MESSAGE))?;
        screenshot_with(args, ctx, None, Some(&playwright))
    } else {
        let browser = resolve_browser(args)?;
        screenshot_with(args, ctx, Some(&browser), None)
    }
}

fn screenshot_with(
    args: &WebScreenshotArgs,
    ctx: &Context,
    browser: Option<&Path>,
    playwright: Option<&Path>,
) -> Result<()> {
    let (url, format) = validate_screenshot_common(args)?;
    let needs_playwright = args.full_page || args.selector.is_some();
    let (backend, program) = if needs_playwright {
        let Some(program) = playwright else {
            bail!("{}", PLAYWRIGHT_REQUIRED_MESSAGE);
        };
        (ScreenshotBackend::Playwright, program)
    } else {
        let Some(program) = browser else {
            bail!("no Chromium-based browser was found or provided");
        };
        (ScreenshotBackend::Chromium, program)
    };
    run_screenshot(args, ctx, &url, format, backend, program)
}

fn combine_child_output(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = stderr.trim();
    let stdout = stdout.trim();
    if !stderr.is_empty() {
        stderr.to_string()
    } else {
        stdout.to_string()
    }
}

fn run_screenshot(
    args: &WebScreenshotArgs,
    ctx: &Context,
    url: &str,
    format: ScreenshotFormat,
    backend: ScreenshotBackend,
    program: &Path,
) -> Result<()> {
    if args.output.exists() && args.output.is_dir() {
        bail!("output path is a directory: {}", args.output.display());
    }
    util::check_output(&args.output, args.overwrite)?;

    let format_label = format_label(format);
    let backend_label = backend.label();
    let output_abs = absolute_path(&args.output);
    let (argv, user_data_dir) = match backend {
        ScreenshotBackend::Chromium => {
            let dir = util::temp_dir("web-chrome");
            (
                build_chromium_args(args, url, format, &output_abs, &dir),
                Some(dir),
            )
        }
        ScreenshotBackend::Playwright => (build_playwright_args(args, url, &output_abs)?, None),
    };
    let command = display_command(program, &argv);
    let will_execute = args.apply && !ctx.dry_run;

    if !will_execute {
        if ctx.json {
            let mut data = json!({
                "status": "planned",
                "url": url,
                "output": output_abs.display().to_string(),
                "format": format_label,
                "backend": backend_label,
                "full_page": args.full_page,
                "selector": args.selector,
                "program": program.display().to_string(),
                "argv": argv,
                "command": command,
                "apply": false,
                "dry_run": ctx.dry_run,
            });
            if ctx.dry_run && args.apply {
                data["note"] =
                    json!("--apply is ignored because --dry-run is active; nothing was captured.");
            }
            json_ok(&data);
        } else if !ctx.quiet {
            ctx.say(&format!(
                "[planned] screenshot {url} -> {}",
                output_abs.display()
            ));
            ctx.say(&format!("[planned] {command}"));
            if ctx.dry_run && args.apply {
                ctx.say("--apply is ignored because --dry-run is active; nothing was captured.");
            }
            ctx.say("Preview only: no screenshot was captured. Use --apply to run the browser.");
        }
        return Ok(());
    }

    if let Some(parent) = args.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    if let Some(dir) = &user_data_dir {
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    }

    let data = json!({
        "url": url,
        "output": output_abs.display().to_string(),
        "format": format_label,
        "backend": backend_label,
        "program": program.display().to_string(),
        "argv": argv.clone(),
        "command": command,
    });

    let output_result = Command::new(program).args(&argv).output();
    if let Some(dir) = &user_data_dir {
        let _ = fs::remove_dir_all(dir);
    }
    let output = match output_result {
        Ok(output) => output,
        Err(error) => {
            let message = format!("failed to run browser ({}): {error}", program.display());
            if ctx.json {
                let mut data = data.clone();
                data["status"] = json!("error");
                json_error(&data, &message);
            }
            bail!(message);
        }
    };
    if !output.status.success() {
        let combined = combine_child_output(&output);
        let status_text = match output.status.code() {
            Some(code) => format!("failed with exit code {code}"),
            None => "failed (terminated by signal)".to_string(),
        };
        let message = if combined.is_empty() {
            format!("browser {status_text}")
        } else {
            format!("browser {status_text}: {}", tail_chars(&combined, 1000))
        };
        if ctx.json {
            let mut data = data.clone();
            data["status"] = json!("error");
            json_error(&data, &message);
        }
        bail!(message);
    }
    if !args.output.is_file() {
        let message = format!(
            "browser exited successfully but did not write {}",
            args.output.display()
        );
        if ctx.json {
            let mut data = data.clone();
            data["status"] = json!("error");
            json_error(&data, &message);
        }
        bail!(message);
    }
    if ctx.json {
        let mut data = data;
        data["status"] = json!("written");
        json_ok(&data);
    } else if !ctx.quiet {
        ctx.say(&format!("[written] {url} -> {}", output_abs.display()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Linkcheck: URL helpers, parsing, and HTTP checks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedLink {
    url: String,
    fragment: Option<String>,
    fragment_only: bool,
}

fn find_scheme(reference: &str) -> Option<&str> {
    let end = reference.find(':')?;
    let scheme = &reference[..end];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '+' || ch == '-' || ch == '.') {
        Some(scheme)
    } else {
        None
    }
}

fn normalize_path(path: &str) -> String {
    let trailing = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let with_slash;
    let path = if path.starts_with('/') {
        path
    } else {
        with_slash = format!("/{path}");
        &with_slash
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut result = format!("/{}", segments.join("/"));
    if trailing && result != "/" && !result.ends_with('/') {
        result.push('/');
    }
    result
}

fn resolve_link(base_url: &str, reference: &str) -> Option<ResolvedLink> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    let (before_fragment, fragment) = match reference.split_once('#') {
        Some((before, fragment)) => (before, (!fragment.is_empty()).then(|| fragment.to_string())),
        None => (reference, None),
    };
    if reference.starts_with('#') {
        return Some(ResolvedLink {
            url: base_url.split('#').next().unwrap_or(base_url).to_string(),
            fragment,
            fragment_only: true,
        });
    }
    if let Some(scheme) = find_scheme(before_fragment) {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let (_, rest) = before_fragment.split_once("://")?;
        let authority = rest.split(['/', '?']).next().unwrap_or("");
        if authority.is_empty() {
            return None;
        }
        return Some(ResolvedLink {
            url: before_fragment.to_string(),
            fragment,
            fragment_only: false,
        });
    }

    let (scheme, base_rest) = base_url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let authority_end = base_rest.find(['/', '?', '#']).unwrap_or(base_rest.len());
    let authority = &base_rest[..authority_end];
    if authority.is_empty() {
        return None;
    }
    let base_path_and_query = &base_rest[authority_end..];
    let (base_path_raw, base_query) = match base_path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (base_path_and_query, None),
    };
    let base_path_raw = base_path_raw.split('#').next().unwrap_or(base_path_raw);
    let base_path = if base_path_raw.is_empty() {
        "/"
    } else {
        base_path_raw
    };

    if let Some(rest) = before_fragment.strip_prefix("//") {
        let host_end = rest.find(['/', '?']).unwrap_or(rest.len());
        if host_end == 0 {
            return None;
        }
        return Some(ResolvedLink {
            url: format!("{scheme}:{before_fragment}"),
            fragment,
            fragment_only: false,
        });
    }

    let (path_ref, query_ref) = match before_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (before_fragment, None),
    };
    let (new_path, new_query): (String, Option<&str>) = if path_ref.is_empty() {
        (base_path.to_string(), query_ref.or(base_query))
    } else if path_ref.starts_with('/') {
        (normalize_path(path_ref), query_ref)
    } else {
        let base_dir = match base_path.rfind('/') {
            Some(index) => &base_path[..=index],
            None => "/",
        };
        (normalize_path(&format!("{base_dir}{path_ref}")), query_ref)
    };
    let mut url = format!("{scheme}://{authority}{new_path}");
    if let Some(query) = new_query {
        url.push('?');
        url.push_str(query);
    }
    Some(ResolvedLink {
        url,
        fragment,
        fragment_only: false,
    })
}

fn host_of_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((host, _)) => format!("[{host}]"),
            None => authority.to_string(),
        }
    } else {
        authority.split(':').next().unwrap_or(authority).to_string()
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn decode_html_entities(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        output.push_str(&rest[..index]);
        let after = &rest[index..];
        if let Some(end) = after.find(';') {
            let entity = &after[1..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some('\u{a0}'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                output.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        output.push('&');
        rest = &after[1..];
    }
    output.push_str(rest);
    output
}

fn href_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|[\s<])href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'<>`]+))"#)
            .expect("href regex")
    })
}

fn anchor_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|[\s<])(?:id|name)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'<>`]+))"#)
            .expect("anchor regex")
    })
}

fn captured_value<'a>(captures: &'a regex::Captures<'a>) -> &'a str {
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .or_else(|| captures.get(3))
        .map(|capture| capture.as_str())
        .unwrap_or("")
}

fn extract_hrefs(html: &str) -> Vec<String> {
    href_regex()
        .captures_iter(html)
        .map(|captures| decode_html_entities(captured_value(&captures).trim()))
        .collect()
}

fn contains_anchor(html: &str, fragment: &str) -> bool {
    let decoded_fragment = util::percent_decode(fragment);
    for captures in anchor_regex().captures_iter(html) {
        let value = decode_html_entities(captured_value(&captures));
        if value == fragment
            || value == decoded_fragment
            || util::percent_decode(&value) == decoded_fragment
        {
            return true;
        }
    }
    false
}

fn discover_links(
    base_url: &str,
    html: &str,
    anchors: bool,
    same_domain: bool,
) -> Vec<(String, Option<String>)> {
    let base_host = host_of_url(base_url);
    let mut targets = BTreeSet::new();
    for href in extract_hrefs(html) {
        let Some(resolved) = resolve_link(base_url, &href) else {
            continue;
        };
        if resolved.fragment_only && !anchors {
            continue;
        }
        if same_domain {
            match host_of_url(&resolved.url) {
                Some(host) if Some(&host) == base_host.as_ref() => {}
                _ => continue,
            }
        }
        targets.insert((resolved.url, resolved.fragment));
    }
    targets.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Linkcheck: fetch, report, and command output
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FetchedPage {
    status: u16,
    final_url: String,
    content_type: Option<String>,
    body: String,
}

fn read_limited_body(reader: impl Read) -> String {
    let mut bytes = Vec::new();
    let _ = reader
        .take(MAX_LINKCHECK_BODY_BYTES)
        .read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn fetch_page(agent: &ureq::Agent, url: &str) -> std::result::Result<FetchedPage, String> {
    let response = match agent
        .get(url)
        .set("User-Agent", LINKCHECK_USER_AGENT)
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let final_url = response.get_url().to_string();
            let content_type = response.header("Content-Type").map(str::to_string);
            let body = read_limited_body(response.into_reader());
            return Ok(FetchedPage {
                status: code,
                final_url,
                content_type,
                body,
            });
        }
        Err(error) => return Err(error.to_string()),
    };
    let status = response.status();
    let final_url = response.get_url().to_string();
    let content_type = response.header("Content-Type").map(str::to_string);
    let body = read_limited_body(response.into_reader());
    Ok(FetchedPage {
        status,
        final_url,
        content_type,
        body,
    })
}

fn is_html_page(page: &FetchedPage) -> bool {
    match page.content_type.as_deref() {
        Some(content_type) => content_type.to_ascii_lowercase().contains("html"),
        None => page.body.trim_start().starts_with('<'),
    }
}

#[derive(Debug, Clone)]
struct LinkResult {
    url: String,
    source: String,
    fragment: Option<String>,
    status: Option<u16>,
    ok: bool,
    final_url: Option<String>,
    error: Option<String>,
    anchor_ok: Option<bool>,
}

impl LinkResult {
    fn to_json(&self) -> Value {
        json!({
            "url": self.url,
            "source": self.source,
            "fragment": self.fragment,
            "status": self.status,
            "ok": self.ok,
            "final_url": self.final_url,
            "error": self.error,
            "anchor_ok": self.anchor_ok,
        })
    }
}

#[derive(Debug, Clone)]
struct LinkcheckReport {
    url: String,
    links: Vec<LinkResult>,
    total_links: usize,
    truncated: bool,
    broken: usize,
    warnings: Vec<String>,
}

impl LinkcheckReport {
    fn summary_json(&self) -> Value {
        json!({
            "url": self.url,
            "total_links": self.total_links,
            "checked_links": self.links.len(),
            "truncated": self.truncated,
            "broken": self.broken,
        })
    }
}

fn validate_linkcheck_options(args: &WebLinkcheckArgs) -> Result<()> {
    if !args.timeout.is_finite() || args.timeout <= 0.0 {
        bail!("--timeout must be a positive number of seconds");
    }
    if args.timeout > 86_400.0 {
        bail!("--timeout must be at most 86400 seconds");
    }
    if args.max_links == 0 {
        bail!("--max-links must be at least 1");
    }
    Ok(())
}

fn check_links(args: &WebLinkcheckArgs) -> Result<LinkcheckReport> {
    let url = validate_http_url(&args.url)?;
    validate_linkcheck_options(args)?;
    let timeout = Duration::try_from_secs_f64(args.timeout).context("--timeout is out of range")?;
    let base_url = url.split('#').next().unwrap_or(&url).to_string();
    let agent = ureq::AgentBuilder::new().timeout(timeout).build();
    let base_page = fetch_page(&agent, &base_url)
        .map_err(|error| anyhow!("failed to fetch {base_url}: {error}"))?;
    if base_page.status >= 400 {
        bail!("failed to fetch {base_url}: HTTP {}", base_page.status);
    }

    let discovered = discover_links(&base_url, &base_page.body, args.anchors, args.same_domain);
    let total_links = discovered.len();
    let truncated = total_links > args.max_links;
    let mut warnings = Vec::new();
    if truncated {
        warnings.push(format!(
            "checked {} of {} unique link(s) (--max-links {})",
            args.max_links, total_links, args.max_links
        ));
    }

    let mut cache: HashMap<String, std::result::Result<FetchedPage, String>> = HashMap::new();
    cache.insert(base_url.clone(), Ok(base_page));
    let mut links = Vec::new();
    for (target, fragment) in discovered.into_iter().take(args.max_links) {
        let outcome = cache
            .entry(target.clone())
            .or_insert_with(|| fetch_page(&agent, &target))
            .clone();
        let mut status = None;
        let mut final_url = None;
        let mut ok;
        let mut error = None;
        let mut anchor_ok = None;
        match outcome {
            Err(fetch_error) => {
                ok = false;
                error = Some(fetch_error);
            }
            Ok(page) => {
                status = Some(page.status);
                final_url = Some(page.final_url.clone());
                ok = page.status < 400;
                if !ok {
                    error = Some(format!("HTTP {}", page.status));
                }
                if ok && args.anchors {
                    if let Some(fragment) = fragment.as_deref() {
                        if is_html_page(&page) {
                            let found = contains_anchor(&page.body, fragment);
                            anchor_ok = Some(found);
                            if !found {
                                ok = false;
                                error = Some(format!("anchor #{fragment} not found"));
                            }
                        } else {
                            warnings.push(format!(
                                "could not verify anchor #{fragment} on non-HTML URL {target}"
                            ));
                        }
                    }
                }
            }
        }
        links.push(LinkResult {
            url: target,
            source: base_url.clone(),
            fragment,
            status,
            ok,
            final_url,
            error,
            anchor_ok,
        });
    }
    let broken = links.iter().filter(|link| !link.ok).count();
    Ok(LinkcheckReport {
        url: base_url,
        links,
        total_links,
        truncated,
        broken,
        warnings,
    })
}

fn linkcheck(args: &WebLinkcheckArgs, ctx: &Context) -> Result<()> {
    let _ = validate_http_url(&args.url)?;
    validate_linkcheck_options(args)?;
    let report = match check_links(args) {
        Ok(report) => report,
        Err(error) => {
            let message = format!("{error:#}");
            if ctx.json {
                json_error(&json!({"status": "error", "url": args.url}), &message);
            }
            return Err(error);
        }
    };

    if ctx.json {
        for link in &report.links {
            let data = link.to_json();
            if link.ok {
                json_ok(&data);
            } else {
                let message = link
                    .error
                    .clone()
                    .unwrap_or_else(|| "broken link".to_string());
                emit_json(&data, false, &[], &[message]);
            }
        }
        let summary = report.summary_json();
        if report.broken == 0 {
            emit_json(&summary, true, &report.warnings, &[]);
        } else {
            emit_json(
                &summary,
                false,
                &report.warnings,
                &[format!("found {} broken link(s)", report.broken)],
            );
        }
    } else if !ctx.quiet {
        for link in &report.links {
            let display_url = match &link.fragment {
                Some(fragment) => format!("{}#{fragment}", link.url),
                None => link.url.clone(),
            };
            if link.ok {
                let status = link
                    .status
                    .map(|status| status.to_string())
                    .unwrap_or_else(|| "---".to_string());
                ctx.say(&format!("[ok] {status} {display_url}"));
            } else {
                let message = link
                    .error
                    .clone()
                    .unwrap_or_else(|| "broken link".to_string());
                ctx.say(&format!("[broken] {display_url} ({message})"));
            }
        }
        for warning in &report.warnings {
            ctx.say(&format!("warning: {warning}"));
        }
        ctx.say(&format!(
            "{} link(s) checked, {} broken",
            report.links.len(),
            report.broken
        ));
    }

    if report.broken > 0 {
        bail!("found {} broken link(s)", report.broken);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;

    use clap::Parser as _;
    use tiny_http::{Header, Response, Server, StatusCode};

    use super::*;
    use crate::test_support::{test_ctx, tmpdir};

    #[derive(clap::Parser, Debug)]
    struct WebCli {
        #[command(subcommand)]
        cmd: WebCmd,
    }

    fn screenshot_args(output: &Path) -> WebScreenshotArgs {
        WebScreenshotArgs {
            url: "https://example.com/page".to_string(),
            output: output.to_path_buf(),
            format: None,
            full_page: false,
            width: 1280,
            height: 800,
            wait: 500,
            selector: None,
            browser: None,
            apply: false,
            overwrite: false,
        }
    }

    fn linkcheck_args(
        url: &str,
        timeout: f64,
        max_links: usize,
        same_domain: bool,
        anchors: bool,
    ) -> WebLinkcheckArgs {
        WebLinkcheckArgs {
            url: url.to_string(),
            timeout,
            max_links,
            same_domain,
            anchors,
        }
    }

    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    // ----------------------------- screenshot tests ------------------------

    #[test]
    fn screenshot_format_is_inferred_and_conflicts_are_rejected() {
        let mut args = screenshot_args(Path::new("shot.png"));
        assert_eq!(resolved_format(&args).unwrap(), ScreenshotFormat::Png);
        args.output = PathBuf::from("shot.PDF");
        assert_eq!(resolved_format(&args).unwrap(), ScreenshotFormat::Pdf);
        args.output = PathBuf::from("shot");
        assert_eq!(resolved_format(&args).unwrap(), ScreenshotFormat::Png);
        args.output = PathBuf::from("shot.jpg");
        assert_eq!(resolved_format(&args).unwrap(), ScreenshotFormat::Png);

        args.output = PathBuf::from("shot.pdf");
        args.format = Some(ScreenshotFormat::Png);
        let error = resolved_format(&args).unwrap_err().to_string();
        assert!(error.contains("does not match"));
        assert!(error.contains("--format png"));

        args.output = PathBuf::from("shot.txt");
        args.format = Some(ScreenshotFormat::Pdf);
        assert_eq!(resolved_format(&args).unwrap(), ScreenshotFormat::Pdf);
    }

    #[test]
    fn screenshot_validation_rejects_bad_urls_dimensions_and_combinations() {
        let mut args = screenshot_args(Path::new("shot.png"));
        for invalid in [
            "",
            "ftp://example.com",
            "example.com",
            "http://",
            "https://a b",
        ] {
            args.url = invalid.to_string();
            assert!(
                validate_http_url(invalid).is_err(),
                "expected rejection: {invalid:?}"
            );
        }
        args.url = "https://example.com/page".to_string();
        args.width = 0;
        assert!(validate_screenshot_common(&args)
            .unwrap_err()
            .to_string()
            .contains("--width"));
        args.width = 1280;
        args.height = 0;
        assert!(validate_screenshot_common(&args)
            .unwrap_err()
            .to_string()
            .contains("--height"));
        args.height = 800;

        args.output = PathBuf::from("shot.pdf");
        args.full_page = true;
        let error = validate_screenshot_common(&args).unwrap_err().to_string();
        assert!(error.contains("--full-page"));
        assert!(error.contains("PDF"));
        args.full_page = false;
        args.selector = Some("main".to_string());
        let error = validate_screenshot_common(&args).unwrap_err().to_string();
        assert!(error.contains("--selector"));
        assert!(error.contains("PDF"));

        args.output = PathBuf::from("shot.png");
        args.selector = Some("main".to_string());
        args.browser = Some("/opt/chrome".to_string());
        let error = validate_screenshot_common(&args).unwrap_err().to_string();
        assert!(error.contains("not supported with the Playwright backend"));
    }

    #[test]
    fn chromium_args_cover_png_pdf_viewport_wait_and_user_data_dir() {
        let mut args = screenshot_args(Path::new("shot.png"));
        let output = Path::new("/tmp/shot.png");
        let user_dir = Path::new("/tmp/tbx-user-data");
        let argv = build_chromium_args(
            &args,
            "https://example.com/page",
            ScreenshotFormat::Png,
            output,
            user_dir,
        );
        let expected = vec![
            "--headless=new".to_string(),
            "--disable-gpu".to_string(),
            "--hide-scrollbars".to_string(),
            format!("--user-data-dir={}", user_dir.display()),
            "--window-size=1280,800".to_string(),
            format!("--screenshot={}", output.display()),
            "--run-all-compositor-stages-before-draw".to_string(),
            "--virtual-time-budget=500".to_string(),
            "https://example.com/page".to_string(),
        ];
        assert_eq!(argv, expected);
        assert!(!argv.iter().any(|arg| arg == "--no-sandbox"));

        args.width = 1440;
        args.height = 900;
        args.wait = 250;
        let pdf_output = Path::new("/tmp/shot.pdf");
        let args_pdf = build_chromium_args(
            &args,
            "https://example.com/page",
            ScreenshotFormat::Pdf,
            pdf_output,
            user_dir,
        );
        assert_eq!(args_pdf[4], "--window-size=1440,900");
        assert!(args_pdf.contains(&format!("--print-to-pdf={}", pdf_output.display())));
        assert!(args_pdf.contains(&"--no-pdf-header-footer".to_string()));
        assert!(!args_pdf.iter().any(|arg| arg.starts_with("--screenshot=")));
        assert_eq!(args_pdf[7], "--virtual-time-budget=250");
        assert_eq!(args_pdf.last().unwrap(), "https://example.com/page");
    }

    #[test]
    fn playwright_args_cover_full_page_selector_viewport_and_browser_mapping() {
        let mut args = screenshot_args(Path::new("shot.png"));
        args.full_page = true;
        args.selector = Some("#app".to_string());
        args.browser = Some("chrome".to_string());
        args.width = 1440;
        args.height = 900;
        args.wait = 250;
        let output = Path::new("/tmp/shot.png");
        let argv = build_playwright_args(&args, "https://example.com/page", output).unwrap();
        assert_eq!(
            argv,
            vec![
                "screenshot".to_string(),
                "--full-page".to_string(),
                "--wait-for-selector".to_string(),
                "#app".to_string(),
                "--wait-for-timeout".to_string(),
                "250".to_string(),
                "--viewport-size".to_string(),
                "1440,900".to_string(),
                "--channel".to_string(),
                "chrome".to_string(),
                "https://example.com/page".to_string(),
                output.display().to_string(),
            ]
        );

        for (browser, flag, value) in [
            ("chromium", "--browser", "chromium"),
            ("msedge", "--channel", "msedge"),
            ("firefox", "--browser", "firefox"),
            ("webkit", "--browser", "webkit"),
        ] {
            args.browser = Some(browser.to_string());
            args.full_page = false;
            args.selector = None;
            let argv = build_playwright_args(&args, "https://example.com/page", output).unwrap();
            let flag_index = argv.iter().position(|arg| arg == flag).unwrap();
            assert_eq!(argv[flag_index + 1], value);
            assert_eq!(argv[argv.len() - 2], "https://example.com/page");
        }

        args.browser = Some("/opt/chrome".to_string());
        assert!(build_playwright_args(&args, "https://example.com/page", output).is_err());
        args.browser = Some("netscape".to_string());
        assert!(build_playwright_args(&args, "https://example.com/page", output).is_err());
    }

    #[test]
    fn full_page_and_selector_require_playwright_with_clear_error() {
        let dir = tmpdir("shot-playwright");
        let args = WebScreenshotArgs {
            full_page: true,
            ..screenshot_args(&dir.join("full.png"))
        };
        let ctx = test_ctx();
        let error = screenshot_with(&args, &ctx, None, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Playwright CLI backend"));
        assert!(error.contains("--full-page"));
        assert!(error.contains("--selector"));
        assert!(!args.output.exists());

        let args = WebScreenshotArgs {
            selector: Some("#app".to_string()),
            ..screenshot_args(&dir.join("selector.png"))
        };
        let error = screenshot_with(&args, &ctx, None, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Playwright CLI backend"));
        assert!(error.contains("--selector"));
    }

    #[test]
    fn screenshot_cli_parses_defaults_and_options() {
        let parsed =
            WebCli::try_parse_from(["web", "screenshot", "https://example.com", "-o", "page.png"])
                .unwrap();
        match parsed.cmd {
            WebCmd::Screenshot(args) => {
                assert_eq!(args.url, "https://example.com");
                assert_eq!(args.output, PathBuf::from("page.png"));
                assert_eq!(args.format, None);
                assert_eq!(args.width, 1280);
                assert_eq!(args.height, 800);
                assert_eq!(args.wait, 500);
                assert!(!args.full_page);
                assert!(args.selector.is_none());
                assert!(!args.apply);
                assert!(!args.overwrite);
            }
            _ => panic!("expected screenshot subcommand"),
        }

        let parsed = WebCli::try_parse_from([
            "web",
            "screenshot",
            "https://example.com",
            "-o",
            "page.png",
            "--format",
            "pdf",
            "--full-page",
            "--width",
            "1440",
            "--height",
            "900",
            "--wait",
            "250",
            "--selector",
            "#app",
            "--browser",
            "chromium",
            "--apply",
            "--overwrite",
        ])
        .unwrap();
        match parsed.cmd {
            WebCmd::Screenshot(args) => {
                assert_eq!(args.format, Some(ScreenshotFormat::Pdf));
                assert!(args.full_page);
                assert_eq!(args.width, 1440);
                assert_eq!(args.height, 900);
                assert_eq!(args.wait, 250);
                assert_eq!(args.selector.as_deref(), Some("#app"));
                assert_eq!(args.browser.as_deref(), Some("chromium"));
                assert!(args.apply);
                assert!(args.overwrite);
            }
            _ => panic!("expected screenshot subcommand"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn screenshot_preview_neither_executes_nor_writes_output() {
        let dir = tmpdir("shot-preview");
        let marker = dir.join("executed");
        let script = write_script(
            &dir,
            "fake-browser",
            &format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
        );
        let args = screenshot_args(&dir.join("shot.png"));
        let ctx = test_ctx();
        screenshot_with(&args, &ctx, Some(&script), None).unwrap();
        assert!(!marker.exists());
        assert!(!args.output.exists());

        let mut dry_args = args.clone();
        dry_args.apply = true;
        let mut dry_ctx = test_ctx();
        dry_ctx.dry_run = true;
        screenshot_with(&dry_args, &dry_ctx, Some(&script), None).unwrap();
        assert!(!marker.exists());
        assert!(!dry_args.output.exists());
    }

    #[cfg(unix)]
    #[test]
    fn screenshot_apply_runs_browser_and_checks_output_and_overwrite() {
        let dir = tmpdir("shot-apply");
        let output = dir.join("shot.png");
        let log = dir.join("argv.log");
        let script = write_script(
            &dir,
            "fake-browser",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --screenshot=*) touch \"${{arg#--screenshot=}}\" ;;\n    --print-to-pdf=*) touch \"${{arg#--print-to-pdf=}}\" ;;\n  esac\ndone\n",
                log.display()
            ),
        );
        let mut args = screenshot_args(&output);
        args.apply = true;
        let ctx = test_ctx();
        screenshot_with(&args, &ctx, Some(&script), None).unwrap();
        assert!(output.is_file());
        let logged = fs::read_to_string(&log).unwrap();
        let argv: Vec<&str> = logged.lines().collect();
        assert_eq!(argv[0], "--headless=new");
        assert!(
            argv.contains(&format!("--screenshot={}", absolute_path(&output).display()).as_str())
        );
        assert_eq!(argv[argv.len() - 1], "https://example.com/page");
        assert!(argv
            .iter()
            .any(|arg| arg.starts_with("--window-size=1280,800")));

        let error = screenshot_with(&args, &ctx, Some(&script), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));
        args.overwrite = true;
        screenshot_with(&args, &ctx, Some(&script), None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn screenshot_apply_reports_missing_output_and_browser_failure() {
        let dir = tmpdir("shot-missing");
        let noop = write_script(&dir, "noop-browser", "#!/bin/sh\nexit 0\n");
        let mut args = screenshot_args(&dir.join("shot.png"));
        args.apply = true;
        let ctx = test_ctx();
        let error = screenshot_with(&args, &ctx, Some(&noop), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("did not write"));
        assert!(!args.output.exists());

        let failing = write_script(
            &dir,
            "failing-browser",
            "#!/bin/sh\necho boom >&2\nexit 7\n",
        );
        let error = screenshot_with(&args, &ctx, Some(&failing), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("exit code 7"));
        assert!(error.contains("boom"));

        // An existing output file must not be replaced without --overwrite.
        fs::write(&args.output, b"old").unwrap();
        let error = screenshot_with(&args, &ctx, Some(&noop), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(&args.output).unwrap(), b"old");
    }

    // ----------------------------- linkcheck tests -------------------------

    fn assert_resolved(
        base: &str,
        reference: &str,
        expected_url: &str,
        expected_fragment: Option<&str>,
    ) {
        let resolved = resolve_link(base, reference)
            .unwrap_or_else(|| panic!("expected {reference:?} to resolve"));
        assert_eq!(resolved.url, expected_url, "reference {reference:?}");
        assert_eq!(
            resolved.fragment.as_deref(),
            expected_fragment,
            "reference {reference:?}"
        );
    }

    #[test]
    fn resolve_link_handles_absolute_relative_query_and_fragments() {
        let base = "https://example.com/docs/page.html?x=1";
        assert_resolved(
            base,
            "https://other.test/a#frag",
            "https://other.test/a",
            Some("frag"),
        );
        assert_resolved(base, "//cdn.test/lib.js", "https://cdn.test/lib.js", None);
        assert_resolved(base, "/root/path", "https://example.com/root/path", None);
        assert_resolved(
            base,
            "sub/page.html",
            "https://example.com/docs/sub/page.html",
            None,
        );
        assert_resolved(base, "../top.html", "https://example.com/top.html", None);
        assert_resolved(base, "./here", "https://example.com/docs/here", None);
        assert_resolved(base, "?q=2", "https://example.com/docs/page.html?q=2", None);
        assert_resolved(
            base,
            "#section",
            "https://example.com/docs/page.html?x=1",
            Some("section"),
        );
        assert_resolved(base, "/x/#y", "https://example.com/x/", Some("y"));
        assert_resolved("https://example.com", "a", "https://example.com/a", None);
        assert_resolved(
            "https://example.com/dir/",
            "a",
            "https://example.com/dir/a",
            None,
        );
        assert_resolved(
            "https://example.com/a/b",
            "../../../c",
            "https://example.com/c",
            None,
        );
        assert_resolved(base, "a/./b/../c", "https://example.com/docs/a/c", None);
        assert_resolved(
            "https://user:pw@example.com:8443/dir/page",
            "../x?y=1#z",
            "https://user:pw@example.com:8443/x?y=1",
            Some("z"),
        );

        let fragment = resolve_link(base, "#section").unwrap();
        assert!(fragment.fragment_only);
        let normal = resolve_link(base, "https://other.test/a").unwrap();
        assert!(!normal.fragment_only);

        for skipped in [
            "",
            "mailto:test@example.com",
            "javascript:void(0)",
            "data:text/plain,x",
            "tel:+123",
            "ftp://example.com/file",
            "https:///missing-host",
            "https:missing-slash",
        ] {
            assert!(
                resolve_link(base, skipped).is_none(),
                "expected link to be skipped: {skipped:?}"
            );
        }
    }

    #[test]
    fn extract_hrefs_handles_quotes_entities_and_unrelated_attributes() {
        let html = r#"<a href="/a?x=1&amp;y=2">a</a>
<A HREF='b'>b</A>
<img src="/img.png">
<a data-href="/skip">x</a>
<a href=/c>c</a>
<link href="/style.css">
<a href="/quote'q">q</a>"#;
        assert_eq!(
            extract_hrefs(html),
            vec![
                "/a?x=1&y=2".to_string(),
                "b".to_string(),
                "/c".to_string(),
                "/style.css".to_string(),
                "/quote'q".to_string(),
            ]
        );
    }

    #[test]
    fn decode_entities_and_anchor_detection_work() {
        assert_eq!(
            decode_html_entities("&amp;&lt;&gt;&quot;&#39;&#x41;&#65;&nbsp;plain&unknown;"),
            "&<>\"'AA\u{a0}plain&unknown;"
        );
        let html = r#"<div class="x" ID='target'></div>
<a name=legacy></a>
<p id="café"></p>
<span data-id="nope"></span>"#;
        assert!(contains_anchor(html, "target"));
        assert!(contains_anchor(html, "legacy"));
        assert!(contains_anchor(html, "caf%C3%A9"));
        assert!(!contains_anchor(html, "nope"));
        assert!(!contains_anchor(html, "missing"));
    }

    #[test]
    fn discover_links_filters_skips_dedupes_sorts_and_honors_same_domain() {
        let html = r##"<a href="/local">l</a>
<a href="https://other.test/x">o</a>
<a href="#self">s</a>
<a href="https://EXAMPLE.com/dup">d</a>
<a href="/local">l</a>
<a href="mailto:a@b">m</a>"##;
        let all = discover_links("https://example.com/page", html, false, false);
        assert_eq!(
            all,
            vec![
                ("https://EXAMPLE.com/dup".to_string(), None),
                ("https://example.com/local".to_string(), None),
                ("https://other.test/x".to_string(), None),
            ]
        );
        let same = discover_links("https://example.com/page", html, false, true);
        assert_eq!(same.len(), 2);
        assert!(same.iter().all(|(url, _)| !url.contains("other.test")));
        let with_anchors = discover_links("https://example.com/page", html, true, true);
        assert_eq!(with_anchors.len(), 3);
        assert!(with_anchors.contains(&(
            "https://example.com/page".to_string(),
            Some("self".to_string())
        )));
        assert_eq!(
            host_of_url("https://EXAMPLE.com:8443/a"),
            Some("example.com".to_string())
        );
        assert_eq!(
            host_of_url("https://user:pw@example.com./a"),
            Some("example.com".to_string())
        );
        assert_eq!(
            host_of_url("ftp://example.com/a"),
            Some("example.com".to_string())
        );
        assert_eq!(host_of_url("not a url"), None);
    }

    #[test]
    fn resolve_link_stays_inside_root_and_preserves_trailing_slashes() {
        let base = "https://example.com/a/b";
        assert_resolved(base, "../../../../c", "https://example.com/c", None);
        assert_resolved(base, "/x/./y/../z/", "https://example.com/x/z/", None);
        assert_resolved(base, "..", "https://example.com/", None);
        assert_resolved(base, ".", "https://example.com/a/", None);
    }

    #[test]
    fn linkcheck_validation_rejects_bad_options() {
        let ctx = test_ctx();
        let _ = &ctx;
        for args in [
            linkcheck_args("ftp://example.com", 10.0, 100, false, false),
            linkcheck_args("https://example.com", 0.0, 100, false, false),
            linkcheck_args("https://example.com", f64::NAN, 100, false, false),
            linkcheck_args("https://example.com", 10.0, 0, false, false),
        ] {
            assert!(check_links(&args).is_err());
        }
        let tool = WebTool {
            cmd: WebCmd::Linkcheck(linkcheck_args("https://example.com", 10.0, 0, false, false)),
        };
        assert!(tool.run(&ctx).is_err());
        let args = linkcheck_args("https://example.com", 10.0, 100, false, false);
        let tool = WebTool {
            cmd: WebCmd::Linkcheck(args),
        };
        assert_eq!(tool.name(), "web");
        assert!(tool.description().contains("screenshot"));
    }

    const LINKS_PAGE: &str = r##"<!doctype html>
<html><body>
<h2 id="section">Section</h2>
<a href="/ok">ok</a>
<a href="/missing">missing</a>
<a href="/redirect">redirect</a>
<a href="/anchors#target">anchor ok</a>
<a href="/anchors#missing">anchor missing</a>
<a href="#section">local</a>
<a href="mailto:test@example.com">mail</a>
<a href="javascript:void(0)">js</a>
</body></html>"##;

    fn start_linkcheck_server() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let server = Server::http("127.0.0.1:0").expect("bind test server");
        let port = server.server_addr().to_ip().expect("ip").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                let request = match server.recv_timeout(Duration::from_millis(25)) {
                    Ok(Some(request)) => request,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let path = request.url().split('?').next().unwrap_or("").to_string();
                let (status, content_type, body, location): (
                    u16,
                    &'static str,
                    &'static str,
                    Option<&'static str>,
                ) = match path.as_str() {
                    "/" => (200, "text/html; charset=utf-8", LINKS_PAGE, None),
                    "/ok" => (
                        200,
                        "text/html; charset=utf-8",
                        "<html><body>ok</body></html>",
                        None,
                    ),
                    "/missing" | "/notfound" => (
                        404,
                        "text/html; charset=utf-8",
                        "<html><body>missing</body></html>",
                        None,
                    ),
                    "/redirect" => (302, "text/plain; charset=utf-8", "", Some("/ok")),
                    "/anchors" => (
                        200,
                        "text/html; charset=utf-8",
                        r#"<html><body><h3 id="target">Target</h3></body></html>"#,
                        None,
                    ),
                    _ => (404, "text/plain; charset=utf-8", "unknown", None),
                };
                let mut response = Response::from_string(body).with_status_code(StatusCode(status));
                response =
                    response.with_header(Header::from_bytes("Content-Type", content_type).unwrap());
                if let Some(location) = location {
                    response =
                        response.with_header(Header::from_bytes("Location", location).unwrap());
                }
                let _ = request.respond(response);
            }
        });
        (format!("http://127.0.0.1:{port}/"), stop, handle)
    }

    fn stop_server(stop: Arc<AtomicBool>, handle: thread::JoinHandle<()>) {
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
    }

    #[test]
    fn linkcheck_reports_status_redirects_and_anchors_against_local_server() {
        let (base, stop, handle) = start_linkcheck_server();
        let args = linkcheck_args(&format!("{base}#ignored"), 2.0, 100, false, true);
        let report = check_links(&args).unwrap();
        assert_eq!(report.url, base);
        assert_eq!(report.total_links, 6);
        assert_eq!(report.links.len(), 6);
        assert_eq!(report.broken, 2);
        assert!(!report.truncated);
        assert!(report.warnings.is_empty());

        let find = |suffix: &str, fragment: Option<&str>| {
            report
                .links
                .iter()
                .find(|link| link.url.ends_with(suffix) && link.fragment.as_deref() == fragment)
                .unwrap_or_else(|| panic!("missing link {suffix} {fragment:?}"))
        };
        let ok = find("/ok", None);
        assert_eq!(ok.status, Some(200));
        assert!(ok.ok);
        assert!(ok.anchor_ok.is_none());
        assert!(ok.final_url.as_deref().unwrap().ends_with("/ok"));

        let missing = find("/missing", None);
        assert_eq!(missing.status, Some(404));
        assert!(!missing.ok);
        assert_eq!(missing.error.as_deref(), Some("HTTP 404"));
        assert!(missing.anchor_ok.is_none());

        let anchor_ok = find("/anchors", Some("target"));
        assert_eq!(anchor_ok.status, Some(200));
        assert!(anchor_ok.ok);
        assert_eq!(anchor_ok.anchor_ok, Some(true));
        assert!(anchor_ok.error.is_none());

        let anchor_missing = find("/anchors", Some("missing"));
        assert_eq!(anchor_missing.status, Some(200));
        assert!(!anchor_missing.ok);
        assert_eq!(anchor_missing.anchor_ok, Some(false));
        assert_eq!(
            anchor_missing.error.as_deref(),
            Some("anchor #missing not found")
        );

        let local = report
            .links
            .iter()
            .find(|link| link.url == base && link.fragment.as_deref() == Some("section"))
            .unwrap();
        assert!(local.ok);
        assert_eq!(local.anchor_ok, Some(true));

        let redirect = find("/redirect", None);
        assert_eq!(redirect.status, Some(200));
        assert!(redirect.ok);
        assert!(redirect.final_url.as_deref().unwrap().ends_with("/ok"));

        let failed_base = linkcheck_args(&format!("{base}notfound"), 2.0, 10, false, false);
        let error = check_links(&failed_base).unwrap_err().to_string();
        assert!(error.contains("failed to fetch"));
        assert!(error.contains("HTTP 404"));

        stop_server(stop, handle);
    }

    #[test]
    fn linkcheck_without_anchors_skips_local_fragments_and_truncates() {
        let (base, stop, handle) = start_linkcheck_server();
        let args = linkcheck_args(&base, 2.0, 2, false, false);
        let report = check_links(&args).unwrap();
        assert_eq!(report.total_links, 5);
        assert_eq!(report.links.len(), 2);
        assert!(report.truncated);
        assert_eq!(report.broken, 0);
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("checked 2 of 5"));
        assert!(report.links.iter().all(|link| link.anchor_ok.is_none()));
        assert!(report.links.iter().all(|link| link.fragment.is_some()));
        stop_server(stop, handle);
    }

    #[test]
    fn linkcheck_tool_runs_and_fails_when_links_are_broken() {
        let (base, stop, handle) = start_linkcheck_server();
        let tool = WebTool {
            cmd: WebCmd::Linkcheck(linkcheck_args(&base, 2.0, 100, false, false)),
        };
        let ctx = test_ctx();
        let error = tool.run(&ctx).unwrap_err().to_string();
        assert!(error.contains("found 1 broken link(s)"), "{error}");
        stop_server(stop, handle);
    }
}
