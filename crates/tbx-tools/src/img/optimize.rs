use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use clap::{Args, ValueEnum};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat};
use indicatif::ProgressBar;
use rayon::prelude::*;
use tbx_core::{json_error, json_ok, Context, Tool};

use super::resize::{collect_images, load_image, probe_image, Probe};

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizeFormat {
    Webp,
    Jpeg,
    Png,
}

impl OptimizeFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }
}

impl std::fmt::Display for OptimizeFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Args, Debug, Clone)]
pub struct ImgOptimizeArgs {
    /// Write optimized images to this directory (required, never overwrites)
    #[arg(short, long, value_name = "DIR")]
    pub output: PathBuf,

    /// Output format
    #[arg(short, long, value_enum, default_value_t = OptimizeFormat::Webp)]
    pub format: OptimizeFormat,

    /// Quality for JPEG and lossy WebP (1-100)
    #[arg(long, default_value_t = 80)]
    pub quality: u8,

    /// Maximum width in pixels; 0 means no width limit
    #[arg(long, default_value_t = 1920)]
    pub max_width: u32,

    /// Maximum height in pixels; 0 means no height limit
    #[arg(long, default_value_t = 1920)]
    pub max_height: u32,

    /// Use lossless WebP encoding instead of cwebp
    #[arg(long)]
    pub lossless: bool,

    /// Recurse into directories
    #[arg(short, long)]
    pub recursive: bool,

    /// Only process these extensions (comma-separated, case-insensitive)
    #[arg(long, value_delimiter = ',', value_name = "LIST")]
    pub ext: Vec<String>,

    /// Actually write optimized images (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Files or directories to process
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptimizeStatus {
    Planned,
    Optimized,
    Error,
}

impl OptimizeStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Optimized => "optimized",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
struct OptimizeJob {
    source: PathBuf,
    target: PathBuf,
    src_size: (u32, u32),
    dst_size: (u32, u32),
    format: OptimizeFormat,
    status: OptimizeStatus,
    bytes: Option<u64>,
    message: Option<String>,
}

#[derive(Debug, Clone)]
struct OptimizeError {
    source: PathBuf,
    message: String,
}

pub struct ImgOptimizeTool {
    pub args: ImgOptimizeArgs,
}

impl Tool for ImgOptimizeTool {
    fn name(&self) -> &'static str {
        "img optimize"
    }

    fn description(&self) -> &'static str {
        "Optimize images for the web"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        self.validate()?;

        let files = collect_images(&self.args.paths, self.args.recursive, &self.args.ext)?;
        if files.is_empty() {
            if !ctx.json {
                ctx.say("No images matched.");
            }
            return Ok(());
        }

        let (mut jobs, errors) = self.plan(&files, ctx);
        let apply = self.args.apply && !ctx.dry_run;
        if !apply {
            if self.args.apply {
                report_message(
                    ctx,
                    "Preview only: --apply is ignored because --dry-run is active; nothing will be written.",
                );
            }
            emit_report(ctx, &jobs, &errors, false);
            if !errors.is_empty() && !ctx.continue_on_error_flag() {
                anyhow::bail!(
                    "aborted: {} image(s) could not be read (use --continue-on-error to skip them)",
                    errors.len()
                );
            }
            return Ok(());
        }

        if !errors.is_empty() && !ctx.continue_on_error_flag() {
            emit_report(ctx, &jobs, &errors, false);
            anyhow::bail!(
                "aborted: {} image(s) could not be read; nothing was written (use --continue-on-error to skip them)",
                errors.len()
            );
        }

        fs::create_dir_all(&self.args.output).map_err(|error| {
            anyhow::anyhow!(
                "failed to create output directory {}: {error}",
                self.args.output.display()
            )
        })?;

        let wants_lossy_webp = self.args.format == OptimizeFormat::Webp && !self.args.lossless;
        let use_cwebp = wants_lossy_webp && cwebp_available();
        if wants_lossy_webp && !use_cwebp {
            report_message(
                ctx,
                "cwebp not found; writing lossless WebP (install cwebp or use --format jpeg).",
            );
        }

        if !jobs.is_empty() {
            apply_jobs(&mut jobs, ctx, self.args.quality, use_cwebp);
        }
        emit_report(ctx, &jobs, &errors, true);

        let failed = errors.len()
            + jobs
                .iter()
                .filter(|job| job.status == OptimizeStatus::Error)
                .count();
        if failed > 0 && !ctx.continue_on_error_flag() {
            anyhow::bail!(
                "aborted: {failed} image(s) failed (use --continue-on-error to keep going)"
            );
        }
        Ok(())
    }
}

impl ImgOptimizeTool {
    fn validate(&self) -> anyhow::Result<()> {
        if self.args.output.as_os_str().is_empty() {
            anyhow::bail!("--output directory cannot be empty");
        }
        if self.args.output.exists() && !self.args.output.is_dir() {
            anyhow::bail!(
                "--output '{}' exists and is not a directory",
                self.args.output.display()
            );
        }
        if self.args.quality == 0 || self.args.quality > 100 {
            anyhow::bail!("--quality must be between 1 and 100");
        }
        Ok(())
    }

    fn plan(&self, files: &[PathBuf], ctx: &Context) -> (Vec<OptimizeJob>, Vec<OptimizeError>) {
        let progress = progress_bar_if_needed(files.len(), ctx);
        if let Some(bar) = &progress {
            bar.set_message("inspecting");
        }
        let probes: Vec<(PathBuf, Result<Probe, String>)> = files
            .par_iter()
            .map(|path| {
                let probe = probe_image(path);
                if let Some(bar) = &progress {
                    bar.inc(1);
                }
                (path.clone(), probe)
            })
            .collect();
        if let Some(bar) = progress {
            bar.finish_and_clear();
        }

        let mut jobs = Vec::new();
        let mut errors = Vec::new();
        let mut reserved = HashSet::new();
        for (source, probe) in probes {
            match probe {
                Ok(probe) => {
                    let dst_size =
                        fit_within(probe.size, self.args.max_width, self.args.max_height);
                    let target = unique_target(
                        &self.args.output,
                        &source,
                        self.args.format.extension(),
                        &mut reserved,
                    );
                    jobs.push(OptimizeJob {
                        source,
                        target,
                        src_size: probe.size,
                        dst_size,
                        format: self.args.format,
                        status: OptimizeStatus::Planned,
                        bytes: None,
                        message: None,
                    });
                }
                Err(message) => errors.push(OptimizeError { source, message }),
            }
        }
        (jobs, errors)
    }
}

fn fit_within((width, height): (u32, u32), max_width: u32, max_height: u32) -> (u32, u32) {
    let width_ratio = if max_width > 0 && width > max_width {
        f64::from(max_width) / f64::from(width)
    } else {
        1.0
    };
    let height_ratio = if max_height > 0 && height > max_height {
        f64::from(max_height) / f64::from(height)
    } else {
        1.0
    };
    let ratio = width_ratio.min(height_ratio);
    if ratio >= 1.0 {
        return (width, height);
    }
    (
        ((f64::from(width) * ratio).round() as u32).max(1),
        ((f64::from(height) * ratio).round() as u32).max(1),
    )
}

fn unique_target(
    dir: &Path,
    source: &Path,
    extension: &str,
    reserved: &mut HashSet<PathBuf>,
) -> PathBuf {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let mut candidate = dir.join(format!("{stem}.{extension}"));
    let mut counter = 1u64;
    while candidate.exists() || reserved.contains(&candidate) {
        candidate = dir.join(format!("{stem}-{counter}.{extension}"));
        counter += 1;
    }
    reserved.insert(candidate.clone());
    candidate
}

fn apply_jobs(jobs: &mut [OptimizeJob], ctx: &Context, quality: u8, use_cwebp: bool) {
    let progress = progress_bar_if_needed(jobs.len(), ctx);
    if let Some(bar) = &progress {
        bar.set_message("optimizing");
    }
    jobs.par_iter_mut().for_each(|job| {
        if job.status == OptimizeStatus::Planned {
            match apply_job(job, quality, use_cwebp) {
                Ok(bytes) => {
                    job.status = OptimizeStatus::Optimized;
                    job.bytes = Some(bytes);
                }
                Err(message) => {
                    job.status = OptimizeStatus::Error;
                    job.message = Some(message);
                }
            }
        }
        if let Some(bar) = &progress {
            bar.inc(1);
        }
    });
    if let Some(bar) = progress {
        bar.finish_and_clear();
    }
}

fn apply_job(job: &OptimizeJob, quality: u8, use_cwebp: bool) -> Result<u64, String> {
    let mut image = load_image(&job.source)?;
    if image.dimensions() != job.dst_size {
        image = image.resize_exact(job.dst_size.0, job.dst_size.1, FilterType::Lanczos3);
    }
    let temp = temp_path(&job.target, "out", job.format.extension());
    if let Err(error) = write_image(&image, &temp, job.format, quality, use_cwebp) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp, &job.target) {
        let _ = fs::remove_file(&temp);
        return Err(format!(
            "failed to move optimized image to {}: {error}",
            job.target.display()
        ));
    }
    fs::metadata(&job.target)
        .map(|metadata| metadata.len())
        .map_err(|error| format!("failed to stat {}: {error}", job.target.display()))
}

fn write_image(
    image: &DynamicImage,
    path: &Path,
    format: OptimizeFormat,
    quality: u8,
    use_cwebp: bool,
) -> Result<(), String> {
    match format {
        OptimizeFormat::Jpeg => {
            let file =
                File::create(path).map_err(|error| format!("cannot create output: {error}"))?;
            let mut writer = BufWriter::new(file);
            {
                let encoder = JpegEncoder::new_with_quality(&mut writer, quality);
                image
                    .write_with_encoder(encoder)
                    .map_err(|error| format!("failed to encode JPEG: {error}"))?;
            }
            writer
                .flush()
                .map_err(|error| format!("failed to flush JPEG: {error}"))
        }
        OptimizeFormat::Png => image
            .save_with_format(path, ImageFormat::Png)
            .map_err(|error| format!("failed to encode PNG: {error}")),
        OptimizeFormat::Webp => {
            if use_cwebp {
                let input = temp_path(path, "cwebp-in", "png");
                image
                    .save_with_format(&input, ImageFormat::Png)
                    .map_err(|error| format!("failed to prepare cwebp input: {error}"))?;
                let output = temp_path(path, "cwebp-out", "webp");
                let bin = cwebp_bin();
                let result = Command::new(&bin)
                    .arg("-quiet")
                    .arg("-q")
                    .arg(quality.to_string())
                    .arg(&input)
                    .arg("-o")
                    .arg(&output)
                    .output();
                let _ = fs::remove_file(&input);
                match result {
                    Ok(result) if result.status.success() => {
                        let rename = fs::rename(&output, path).map_err(|error| {
                            format!("failed to move cwebp output into place: {error}")
                        });
                        if rename.is_err() {
                            let _ = fs::remove_file(&output);
                        }
                        rename
                    }
                    Ok(result) => {
                        let _ = fs::remove_file(&output);
                        Err(format!(
                            "cwebp failed: {}",
                            String::from_utf8_lossy(&result.stderr).trim()
                        ))
                    }
                    Err(error) => {
                        let _ = fs::remove_file(&output);
                        Err(format!("failed to run cwebp ({bin}): {error}"))
                    }
                }
            } else {
                image
                    .save_with_format(path, ImageFormat::WebP)
                    .map_err(|error| format!("failed to encode WebP: {error}"))
            }
        }
    }
}

fn cwebp_bin() -> String {
    std::env::var("TBX_CWEBP").unwrap_or_else(|_| "cwebp".to_string())
}

fn cwebp_available() -> bool {
    Command::new(cwebp_bin())
        .arg("-version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn temp_path(target: &Path, tag: &str, extension: &str) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".tbx-optimize-{}-{tag}-{id}.{extension}",
        std::process::id()
    ))
}

fn progress_bar_if_needed(count: usize, ctx: &Context) -> Option<ProgressBar> {
    (count > 1 && !ctx.quiet).then(|| tbx_core::progress_bar(count as u64))
}

fn report_message(ctx: &Context, message: &str) {
    if ctx.json {
        if !ctx.quiet {
            eprintln!("{message}");
        }
    } else {
        ctx.say(message);
    }
}

fn job_json(job: &OptimizeJob) -> serde_json::Value {
    if job.status == OptimizeStatus::Error {
        return serde_json::json!({
            "source": job.source.to_string_lossy(),
            "status": job.status.as_str(),
            "error": job.message.as_deref().unwrap_or("unknown error"),
        });
    }
    let mut value = serde_json::json!({
        "source": job.source.to_string_lossy(),
        "target": job.target.to_string_lossy(),
        "width": job.dst_size.0,
        "height": job.dst_size.1,
        "format": job.format.as_str(),
        "status": job.status.as_str(),
    });
    if let Some(bytes) = job.bytes {
        value["bytes"] = serde_json::json!(bytes);
    }
    value
}

fn emit_report(ctx: &Context, jobs: &[OptimizeJob], errors: &[OptimizeError], applied: bool) {
    if ctx.json {
        for job in jobs {
            let value = job_json(job);
            if job.status == OptimizeStatus::Error {
                json_error(&value, job.message.as_deref().unwrap_or("unknown error"));
            } else {
                json_ok(&value);
            }
        }
        for error in errors {
            json_error(
                &serde_json::json!({
                    "source": error.source.to_string_lossy(),
                    "status": "error",
                    "error": error.message,
                }),
                &error.message,
            );
        }
        return;
    }

    for job in jobs {
        if let Some(message) = &job.message {
            eprintln!("[error] {}: {message}", job.source.display());
        } else if job.status == OptimizeStatus::Planned {
            ctx.say(&format!(
                "[planned] {} ({}x{}) -> {} ({}x{}, {})",
                job.source.display(),
                job.src_size.0,
                job.src_size.1,
                job.target.display(),
                job.dst_size.0,
                job.dst_size.1,
                job.format
            ));
        } else {
            ctx.say(&format!(
                "[optimized] {} ({}x{}) -> {} ({}x{}, {}, {} bytes)",
                job.source.display(),
                job.src_size.0,
                job.src_size.1,
                job.target.display(),
                job.dst_size.0,
                job.dst_size.1,
                job.format,
                job.bytes.unwrap_or(0)
            ));
        }
    }
    for error in errors {
        eprintln!("[error] {}: {}", error.source.display(), error.message);
    }

    if !ctx.quiet {
        if applied {
            let optimized = jobs
                .iter()
                .filter(|job| job.status == OptimizeStatus::Optimized)
                .count();
            let failed = jobs
                .iter()
                .filter(|job| job.status == OptimizeStatus::Error)
                .count()
                + errors.len();
            ctx.say(&format!(
                "Optimized {optimized} image(s), {failed} error(s)."
            ));
        } else {
            ctx.say(&format!(
                "Preview only: {} image(s) would be optimized. Use --apply to write them.",
                jobs.len()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use image::{Rgb, RgbImage};

    fn write_png(path: &Path, width: u32, height: u32) {
        RgbImage::from_pixel(width, height, Rgb([10, 20, 30]))
            .save(path)
            .unwrap();
    }

    fn args(output: PathBuf, format: OptimizeFormat, apply: bool) -> ImgOptimizeArgs {
        ImgOptimizeArgs {
            output,
            format,
            quality: 80,
            max_width: 1920,
            max_height: 1920,
            lossless: true,
            recursive: false,
            ext: Vec::new(),
            apply,
            paths: Vec::new(),
        }
    }

    #[test]
    fn fit_within_preserves_aspect_ratio_and_does_not_upscale() {
        assert_eq!(fit_within((4000, 3000), 1920, 1920), (1920, 1440));
        assert_eq!(fit_within((800, 600), 1920, 1920), (800, 600));
        assert_eq!(fit_within((800, 600), 400, 0), (400, 300));
        assert_eq!(fit_within((800, 2400), 0, 1200), (400, 1200));
        assert_eq!(fit_within((800, 600), 0, 0), (800, 600));
    }

    #[test]
    fn preview_does_not_create_output() {
        let dir = tmpdir("img-optimize-preview");
        let source = dir.join("photo.png");
        write_png(&source, 20, 10);
        let output = dir.join("out");
        let mut args = args(output.clone(), OptimizeFormat::Jpeg, false);
        args.paths = vec![source];
        ImgOptimizeTool { args }.run(&test_ctx()).unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn apply_writes_resized_jpeg() {
        let dir = tmpdir("img-optimize-jpeg");
        let source = dir.join("photo.png");
        write_png(&source, 20, 10);
        let output = dir.join("out");
        let mut args = args(output.clone(), OptimizeFormat::Jpeg, true);
        args.max_width = 10;
        args.max_height = 10;
        args.paths = vec![source];
        ImgOptimizeTool { args }.run(&test_ctx()).unwrap();
        let target = output.join("photo.jpg");
        assert!(target.exists());
        let image = image::open(target).unwrap();
        assert_eq!(image.dimensions(), (10, 5));
    }

    #[test]
    fn apply_writes_lossless_webp() {
        let dir = tmpdir("img-optimize-webp");
        let source = dir.join("photo.png");
        write_png(&source, 20, 10);
        let output = dir.join("out");
        let mut args = args(output.clone(), OptimizeFormat::Webp, true);
        args.paths = vec![source];
        ImgOptimizeTool { args }.run(&test_ctx()).unwrap();
        let target = output.join("photo.webp");
        assert!(target.exists());
        let image = image::open(target).unwrap();
        assert_eq!(image.dimensions(), (20, 10));
    }

    #[test]
    fn collisions_get_a_suffix() {
        let dir = tmpdir("img-optimize-collision");
        let source = dir.join("photo.png");
        write_png(&source, 20, 10);
        let output = dir.join("out");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("photo.jpg"), b"existing").unwrap();
        let mut args = args(output.clone(), OptimizeFormat::Jpeg, true);
        args.paths = vec![source];
        ImgOptimizeTool { args }.run(&test_ctx()).unwrap();
        assert_eq!(fs::read(output.join("photo.jpg")).unwrap(), b"existing");
        assert!(output.join("photo-1.jpg").exists());
    }

    #[test]
    fn json_report_has_stable_fields() {
        let job = OptimizeJob {
            source: PathBuf::from("in.png"),
            target: PathBuf::from("out.webp"),
            src_size: (20, 10),
            dst_size: (10, 5),
            format: OptimizeFormat::Webp,
            status: OptimizeStatus::Optimized,
            bytes: Some(42),
            message: None,
        };
        let value = job_json(&job);
        assert_eq!(value["source"], "in.png");
        assert_eq!(value["width"], 10);
        assert_eq!(value["format"], "webp");
        assert_eq!(value["status"], "optimized");
        assert_eq!(value["bytes"], 42);

        let error = OptimizeJob {
            status: OptimizeStatus::Error,
            message: Some("bad image".to_string()),
            ..job
        };
        let value = job_json(&error);
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], "bad image");
    }
}
