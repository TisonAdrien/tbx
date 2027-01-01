use clap::{ArgGroup, Args, ValueEnum};
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader,
};
use indicatif::ProgressBar;
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use tbx_core::{json_error, json_ok, Context, Tool};
use walkdir::WalkDir;

const SUPPORTED_EXTENSIONS: &[&str] = &[
    "bmp", "gif", "ico", "jpeg", "jpg", "png", "tif", "tiff", "webp",
];
const JPEG_QUALITY: u8 = 90;
const TEMP_ATTEMPTS: usize = 1_000;

/// How the output dimensions are chosen.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitMode {
    /// Fit inside the box while preserving the aspect ratio.
    Contain,
    /// Fill the box, preserving the aspect ratio and cropping the overflow.
    Cover,
    /// Stretch to the exact dimensions.
    Fill,
}

impl FitMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Contain => "contain",
            Self::Cover => "cover",
            Self::Fill => "fill",
        }
    }
}

impl std::fmt::Display for FitMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resize images in batch.
#[derive(Args, Debug, Clone)]
#[command(group(
    ArgGroup::new("dimensions")
        .required(true)
        .multiple(true)
        .args(["width", "height"])
))]
pub struct ImgResizeArgs {
    /// Target width in pixels (preserves aspect ratio unless --fit fill).
    #[arg(short = 'w', long, value_parser = parse_dimension)]
    pub width: Option<u32>,

    /// Target height in pixels (preserves aspect ratio unless --fit fill).
    #[arg(long, value_parser = parse_dimension)]
    pub height: Option<u32>,

    /// Resize mode used when both --width and --height are provided.
    #[arg(short = 'f', long, value_enum, default_value_t = FitMode::Contain)]
    pub fit: FitMode,

    /// Write resized images to this directory instead of overwriting sources.
    #[arg(short = 'o', long, value_name = "DIR")]
    pub output: Option<PathBuf>,

    /// Recurse into directories.
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Only process these extensions (comma-separated, case-insensitive).
    #[arg(long, value_delimiter = ',', value_name = "LIST")]
    pub ext: Vec<String>,

    /// Actually write the resized images (otherwise preview only).
    #[arg(long)]
    pub apply: bool,

    /// Files or directories to process.
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,
}

/// Resize tool implementation.
#[derive(Debug, Clone)]
pub struct ImgResizeTool {
    pub args: ImgResizeArgs,
}

impl Tool for ImgResizeTool {
    fn name(&self) -> &'static str {
        "img resize"
    }

    fn description(&self) -> &'static str {
        "Resize images in batch"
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

        if let Some(output) = &self.args.output {
            if !jobs.is_empty() {
                fs::create_dir_all(output).map_err(|e| {
                    anyhow::anyhow!(
                        "failed to create output directory {}: {e}",
                        output.display()
                    )
                })?;
            }
        }

        if !jobs.is_empty() {
            apply_jobs(&mut jobs, ctx);
        }

        emit_report(ctx, &jobs, &errors, true);

        let failed = errors.len()
            + jobs
                .iter()
                .filter(|job| job.status == ResizeStatus::Error)
                .count();
        if failed > 0 && !ctx.continue_on_error_flag() {
            anyhow::bail!(
                "aborted: {failed} image(s) failed (use --continue-on-error to keep going)"
            );
        }

        Ok(())
    }
}

impl ImgResizeTool {
    fn validate(&self) -> anyhow::Result<()> {
        if self.args.width.is_none() && self.args.height.is_none() {
            anyhow::bail!("at least one of --width or --height is required");
        }
        if self.args.width == Some(0) || self.args.height == Some(0) {
            anyhow::bail!("dimensions must be greater than 0");
        }
        if let Some(output) = &self.args.output {
            if output.as_os_str().is_empty() {
                anyhow::bail!("--output directory cannot be empty");
            }
            if output.exists() && !output.is_dir() {
                anyhow::bail!(
                    "--output '{}' exists and is not a directory",
                    output.display()
                );
            }
        }
        Ok(())
    }

    fn plan(&self, files: &[PathBuf], ctx: &Context) -> (Vec<ImageJob>, Vec<ImageError>) {
        let progress = progress_bar_if_needed(files.len(), ctx);
        if let Some(pb) = &progress {
            pb.set_message("inspecting");
        }

        let probes: Vec<(PathBuf, Result<Probe, String>)> = files
            .par_iter()
            .map(|path| {
                let probe = probe_image(path);
                if let Some(pb) = &progress {
                    pb.inc(1);
                }
                (path.clone(), probe)
            })
            .collect();

        if let Some(pb) = &progress {
            pb.finish_and_clear();
        }

        let mut jobs = Vec::new();
        let mut errors = Vec::new();
        let mut reserved = HashSet::new();

        for (path, result) in probes {
            match result {
                Ok(probe) => {
                    let plan =
                        compute_plan(probe.size, self.args.width, self.args.height, self.args.fit);
                    let dst_size = plan.dimensions();
                    let target = match &self.args.output {
                        Some(dir) => unique_target(dir, &path, &mut reserved),
                        None => path.clone(),
                    };
                    let status = if target == path && dst_size == probe.size {
                        ResizeStatus::NoOp
                    } else {
                        ResizeStatus::Planned
                    };
                    jobs.push(ImageJob {
                        source: path,
                        target,
                        format: probe.format,
                        src_size: probe.size,
                        dst_size,
                        plan,
                        status,
                        message: None,
                    });
                }
                Err(message) => errors.push(ImageError {
                    source: path,
                    message,
                }),
            }
        }

        (jobs, errors)
    }
}

fn parse_dimension(value: &str) -> Result<u32, String> {
    let parsed: u32 = value
        .parse()
        .map_err(|_| format!("invalid dimension: expected a positive integer, got '{value}'"))?;
    if parsed == 0 {
        Err("dimension must be greater than 0".to_string())
    } else {
        Ok(parsed)
    }
}

pub(crate) fn collect_images(
    paths: &[PathBuf],
    recursive: bool,
    ext_filter: &[String],
) -> anyhow::Result<Vec<PathBuf>> {
    let filter: HashSet<String> = ext_filter
        .iter()
        .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|ext| !ext.is_empty())
        .collect();

    let mut files = Vec::new();
    for path in paths {
        if path.is_file() {
            if is_supported_image(path, &filter) {
                files.push(path.clone());
            }
        } else if path.is_dir() {
            let walker = WalkDir::new(path).max_depth(if recursive { usize::MAX } else { 1 });
            for entry in walker.into_iter().flatten() {
                if entry.file_type().is_file() && is_supported_image(entry.path(), &filter) {
                    files.push(entry.into_path());
                }
            }
        } else {
            anyhow::bail!("path does not exist: {}", path.display());
        }
    }

    files.sort();
    files.dedup();
    Ok(files)
}

fn is_supported_image(path: &Path, filter: &HashSet<String>) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS.contains(&ext.as_str()) && (filter.is_empty() || filter.contains(&ext))
}

pub(crate) fn probe_image(path: &Path) -> Result<Probe, String> {
    let reader = ImageReader::open(path)
        .map_err(|e| format!("cannot open: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("cannot read image header: {e}"))?;

    let sniffed = reader
        .format()
        .ok_or_else(|| "unrecognized image format".to_string())?;
    let format = ImageFormat::from_path(path).unwrap_or(sniffed);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("cannot decode image: {e}"))?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err("image has zero dimensions".to_string());
    }
    let size = if swaps_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    };

    if is_animated(path, sniffed)? {
        return Err("animated GIF and WebP images are not supported".to_string());
    }

    Ok(Probe { format, size })
}

fn is_animated(path: &Path, format: ImageFormat) -> Result<bool, String> {
    match format {
        ImageFormat::Gif => {
            let file = File::open(path).map_err(|e| format!("cannot open: {e}"))?;
            let decoder = GifDecoder::new(BufReader::new(file))
                .map_err(|e| format!("cannot decode GIF: {e}"))?;
            Ok(decoder.into_frames().take(2).count() > 1)
        }
        ImageFormat::WebP => {
            let file = File::open(path).map_err(|e| format!("cannot open: {e}"))?;
            let decoder = WebPDecoder::new(BufReader::new(file))
                .map_err(|e| format!("cannot decode WebP: {e}"))?;
            Ok(decoder.has_animation())
        }
        _ => Ok(false),
    }
}

fn swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

pub(crate) fn load_image(path: &Path) -> Result<DynamicImage, String> {
    let reader = ImageReader::open(path)
        .map_err(|e| format!("cannot open: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("cannot read image header: {e}"))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("cannot decode image: {e}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image =
        DynamicImage::from_decoder(decoder).map_err(|e| format!("failed to decode image: {e}"))?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn apply_jobs(jobs: &mut [ImageJob], ctx: &Context) {
    let progress = progress_bar_if_needed(jobs.len(), ctx);
    if let Some(pb) = &progress {
        pb.set_message("resizing");
    }

    jobs.par_iter_mut().enumerate().for_each(|(index, job)| {
        if job.status == ResizeStatus::Planned {
            match apply_job(job, index) {
                Ok(status) => job.status = status,
                Err(message) => {
                    job.status = ResizeStatus::Error;
                    job.message = Some(message);
                }
            }
        }
        if let Some(pb) = &progress {
            pb.inc(1);
        }
    });

    if let Some(pb) = &progress {
        pb.finish_and_clear();
    }
}

fn apply_job(job: &ImageJob, index: usize) -> Result<ResizeStatus, String> {
    if job.target.is_dir() {
        return Err(format!("target is a directory: {}", job.target.display()));
    }

    if job.dst_size == job.src_size {
        if job.target == job.source {
            return Ok(ResizeStatus::NoOp);
        }
        fs::copy(&job.source, &job.target).map_err(|e| {
            format!(
                "failed to copy {} to {}: {e}",
                job.source.display(),
                job.target.display()
            )
        })?;
        return Ok(ResizeStatus::Copied);
    }

    let image = load_image(&job.source)?;
    let actual_size = image.dimensions();
    if actual_size != job.src_size {
        return Err(format!(
            "source dimensions changed from {}x{} to {}x{} during processing",
            job.src_size.0, job.src_size.1, actual_size.0, actual_size.1
        ));
    }

    let resized = apply_plan(&image, job.plan);
    write_image(&resized, &job.target, job.format, index)?;
    Ok(ResizeStatus::Resized)
}

fn apply_plan(image: &DynamicImage, plan: ResizePlan) -> DynamicImage {
    match plan {
        ResizePlan::Contain(width, height) | ResizePlan::Fill(width, height) => {
            image.resize_exact(width, height, FilterType::CatmullRom)
        }
        ResizePlan::Cover(width, height) => {
            image.resize_to_fill(width, height, FilterType::CatmullRom)
        }
    }
}

fn write_image(
    image: &DynamicImage,
    target: &Path,
    format: ImageFormat,
    index: usize,
) -> Result<(), String> {
    let parent = parent_dir(target);
    let (temp, file) = create_temp_file(parent, index)?;
    let mut writer = BufWriter::new(file);

    let encode_result = encode_image(image, &mut writer, format);
    let result = match encode_result {
        Ok(()) => writer
            .flush()
            .map_err(|e| format!("failed to flush {}: {e}", temp.display())),
        Err(error) => Err(error),
    };
    drop(writer);

    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }

    if let Err(error) = replace_target(&temp, target, index) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }

    Ok(())
}

fn encode_image(
    image: &DynamicImage,
    writer: &mut BufWriter<File>,
    format: ImageFormat,
) -> Result<(), String> {
    match format {
        ImageFormat::Jpeg => {
            let encoder = JpegEncoder::new_with_quality(&mut *writer, JPEG_QUALITY);
            image
                .write_with_encoder(encoder)
                .map_err(|e| format!("failed to encode JPEG: {e}"))
        }
        _ => image
            .write_to(&mut *writer, format)
            .map_err(|e| format!("failed to encode {format:?}: {e}")),
    }
}

fn create_temp_file(parent: &Path, index: usize) -> Result<(PathBuf, File), String> {
    for attempt in 0..TEMP_ATTEMPTS {
        let candidate = parent.join(format!(
            ".tbx-img-{}-{index}-{attempt}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "failed to create a temporary file in {}: {error}",
                    parent.display()
                ));
            }
        }
    }
    Err(format!(
        "could not find a free temporary filename in {}",
        parent.display()
    ))
}

fn replace_target(temp: &Path, target: &Path, index: usize) -> Result<(), String> {
    if target.is_dir() {
        return Err(format!("target is a directory: {}", target.display()));
    }

    let parent = parent_dir(target);
    let backup = create_backup_path(parent, index)?;
    let had_target = match fs::rename(target, &backup) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            return Err(format!(
                "failed to stage existing target {}: {error}",
                target.display()
            ));
        }
    };

    if let Err(error) = fs::rename(temp, target) {
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        return Err(format!("failed to replace {}: {error}", target.display()));
    }

    if had_target {
        let _ = fs::remove_file(&backup);
    }

    Ok(())
}

fn create_backup_path(parent: &Path, index: usize) -> Result<PathBuf, String> {
    for attempt in 0..TEMP_ATTEMPTS {
        let candidate = parent.join(format!(
            ".tbx-img-{}-{index}-{attempt}.bak",
            std::process::id()
        ));
        if fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "could not find a free backup filename in {}",
        parent.display()
    ))
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn compute_plan(
    size: (u32, u32),
    width: Option<u32>,
    height: Option<u32>,
    fit: FitMode,
) -> ResizePlan {
    match (width, height) {
        (Some(width), Some(height)) => match fit {
            FitMode::Contain => {
                let (new_width, new_height) =
                    resize_dimensions(size.0, size.1, width, height, false);
                ResizePlan::Contain(new_width, new_height)
            }
            FitMode::Cover => ResizePlan::Cover(width, height),
            FitMode::Fill => ResizePlan::Fill(width, height),
        },
        (Some(width), None) => {
            let (new_width, new_height) = resize_dimensions(size.0, size.1, width, u32::MAX, false);
            ResizePlan::Contain(new_width, new_height)
        }
        (None, Some(height)) => {
            let (new_width, new_height) =
                resize_dimensions(size.0, size.1, u32::MAX, height, false);
            ResizePlan::Contain(new_width, new_height)
        }
        (None, None) => ResizePlan::Contain(size.0, size.1),
    }
}

fn resize_dimensions(
    width: u32,
    height: u32,
    new_width: u32,
    new_height: u32,
    fill: bool,
) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }

    let width_ratio = f64::from(new_width) / f64::from(width);
    let height_ratio = f64::from(new_height) / f64::from(height);
    let ratio = if fill {
        f64::max(width_ratio, height_ratio)
    } else {
        f64::min(width_ratio, height_ratio)
    };

    let scaled_width = u64::max((f64::from(width) * ratio).round() as u64, 1);
    let scaled_height = u64::max((f64::from(height) * ratio).round() as u64, 1);

    if scaled_width > u64::from(u32::MAX) {
        let ratio = f64::from(u32::MAX) / f64::from(width);
        (
            u32::MAX,
            u64::max((f64::from(height) * ratio).round() as u64, 1).min(u64::from(u32::MAX)) as u32,
        )
    } else if scaled_height > u64::from(u32::MAX) {
        let ratio = f64::from(u32::MAX) / f64::from(height);
        (
            u64::max((f64::from(width) * ratio).round() as u64, 1).min(u64::from(u32::MAX)) as u32,
            u32::MAX,
        )
    } else {
        (scaled_width as u32, scaled_height as u32)
    }
}

fn unique_target(dir: &Path, source: &Path, reserved: &mut HashSet<PathBuf>) -> PathBuf {
    let original = source
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    let mut candidate = dir.join(&original);

    if candidate.exists() || reserved.contains(&candidate) {
        let stem = source
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extension = source
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned());
        let mut counter = 1u64;
        loop {
            let name = match &extension {
                Some(ext) => format!("{stem}-{counter}.{ext}"),
                None => format!("{stem}-{counter}"),
            };
            candidate = dir.join(name);
            if !candidate.exists() && !reserved.contains(&candidate) {
                break;
            }
            counter += 1;
        }
    }

    reserved.insert(candidate.clone());
    candidate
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

fn emit_report(ctx: &Context, jobs: &[ImageJob], errors: &[ImageError], applied: bool) {
    if ctx.json {
        for job in jobs {
            let value: serde_json::Value =
                serde_json::from_str(&job_json_line(job)).expect("resize JSON line must be valid");
            if job.status == ResizeStatus::Error {
                json_error(&value, job.message.as_deref().unwrap_or("unknown error"));
            } else {
                json_ok(&value);
            }
        }
        for error in errors {
            let value: serde_json::Value =
                serde_json::from_str(&error_json_line(&error.source, &error.message))
                    .expect("resize error JSON line must be valid");
            json_error(&value, &error.message);
        }
        return;
    }

    if jobs.is_empty() && errors.is_empty() {
        ctx.say("No images matched.");
        return;
    }

    for job in jobs {
        ctx.say(&format_job(job));
    }
    for error in errors {
        ctx.say(&format!(
            "[error] {}: {}",
            error.source.display(),
            error.message
        ));
    }

    let resized = jobs
        .iter()
        .filter(|job| job.status == ResizeStatus::Resized)
        .count();
    let copied = jobs
        .iter()
        .filter(|job| job.status == ResizeStatus::Copied)
        .count();
    let unchanged = jobs
        .iter()
        .filter(|job| job.status == ResizeStatus::NoOp)
        .count();
    let planned = jobs
        .iter()
        .filter(|job| job.status == ResizeStatus::Planned)
        .count();
    let failed = errors.len()
        + jobs
            .iter()
            .filter(|job| job.status == ResizeStatus::Error)
            .count();

    if applied {
        ctx.say(&format!(
            "Done: {resized} resized, {copied} copied, {unchanged} unchanged, {failed} failed."
        ));
    } else {
        ctx.say(&format!(
            "Preview: {planned} would be processed, {unchanged} unchanged, {failed} failed."
        ));
        if planned > 0 {
            ctx.say("Preview only: no files were written. Pass --apply to write.");
        }
    }
}

fn format_job(job: &ImageJob) -> String {
    match job.status {
        ResizeStatus::Planned => {
            if job.target == job.source {
                format!(
                    "[resize] {} ({}x{}) -> {}x{} (in place)",
                    job.source.display(),
                    job.src_size.0,
                    job.src_size.1,
                    job.dst_size.0,
                    job.dst_size.1
                )
            } else if job.dst_size == job.src_size {
                format!(
                    "[copy] {} -> {} ({}x{})",
                    job.source.display(),
                    job.target.display(),
                    job.dst_size.0,
                    job.dst_size.1
                )
            } else {
                format!(
                    "[resize] {} -> {} ({}x{})",
                    job.source.display(),
                    job.target.display(),
                    job.dst_size.0,
                    job.dst_size.1
                )
            }
        }
        ResizeStatus::NoOp => format!(
            "[unchanged] {} ({}x{})",
            job.source.display(),
            job.src_size.0,
            job.src_size.1
        ),
        ResizeStatus::Resized => {
            if job.target == job.source {
                format!(
                    "[resized] {} ({}x{}) (in place)",
                    job.source.display(),
                    job.dst_size.0,
                    job.dst_size.1
                )
            } else {
                format!(
                    "[resized] {} -> {} ({}x{})",
                    job.source.display(),
                    job.target.display(),
                    job.dst_size.0,
                    job.dst_size.1
                )
            }
        }
        ResizeStatus::Copied => format!(
            "[copied] {} -> {} ({}x{})",
            job.source.display(),
            job.target.display(),
            job.dst_size.0,
            job.dst_size.1
        ),
        ResizeStatus::Error => format!(
            "[error] {}: {}",
            job.source.display(),
            job.message.as_deref().unwrap_or("unknown error")
        ),
    }
}

fn job_json_line(job: &ImageJob) -> String {
    if job.status == ResizeStatus::Error {
        return error_json_line(
            &job.source,
            job.message.as_deref().unwrap_or("unknown error"),
        );
    }

    format!(
        "{{\"source\":\"{}\",\"target\":\"{}\",\"width\":{},\"height\":{},\"status\":\"{}\"}}",
        escape_json(&job.source.display().to_string()),
        escape_json(&job.target.display().to_string()),
        job.dst_size.0,
        job.dst_size.1,
        job.status.as_str()
    )
}

fn error_json_line(source: &Path, message: &str) -> String {
    format!(
        "{{\"source\":\"{}\",\"status\":\"error\",\"error\":\"{}\"}}",
        escape_json(&source.display().to_string()),
        escape_json(message)
    )
}

fn escape_json(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            character if character < '\u{20}' => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out
}

#[derive(Debug, Clone)]
pub(crate) struct Probe {
    pub(crate) format: ImageFormat,
    pub(crate) size: (u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizePlan {
    Contain(u32, u32),
    Cover(u32, u32),
    Fill(u32, u32),
}

impl ResizePlan {
    fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Contain(width, height)
            | Self::Cover(width, height)
            | Self::Fill(width, height) => (width, height),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeStatus {
    Planned,
    Resized,
    Copied,
    NoOp,
    Error,
}

impl ResizeStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Resized => "resized",
            Self::Copied => "copied",
            Self::NoOp => "noop",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
struct ImageJob {
    source: PathBuf,
    target: PathBuf,
    format: ImageFormat,
    src_size: (u32, u32),
    dst_size: (u32, u32),
    plan: ResizePlan,
    status: ResizeStatus,
    message: Option<String>,
}

#[derive(Debug, Clone)]
struct ImageError {
    source: PathBuf,
    message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Frame, Rgb, RgbImage, Rgba, RgbaImage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    fn tmpdir(name: &str) -> PathBuf {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("tbx-img-test-{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_ctx() -> Context {
        Context {
            dry_run: false,
            quiet: true,
            verbose: false,
            json: false,
            continue_on_error: false,
        }
    }

    fn base_args(paths: Vec<PathBuf>) -> ImgResizeArgs {
        ImgResizeArgs {
            width: Some(20),
            height: None,
            fit: FitMode::Contain,
            output: None,
            recursive: false,
            ext: Vec::new(),
            apply: false,
            paths,
        }
    }

    fn make_png(path: &Path, width: u32, height: u32, color: [u8; 3]) {
        RgbImage::from_pixel(width, height, Rgb(color))
            .save(path)
            .unwrap();
    }

    fn make_animated_gif(path: &Path) {
        let file = File::create(path).unwrap();
        let mut encoder = GifEncoder::new(file);
        encoder
            .encode_frame(Frame::new(RgbaImage::from_pixel(
                2,
                2,
                Rgba([255, 0, 0, 255]),
            )))
            .unwrap();
        encoder
            .encode_frame(Frame::new(RgbaImage::from_pixel(
                2,
                2,
                Rgba([0, 255, 0, 255]),
            )))
            .unwrap();
    }

    #[test]
    fn plans_contain_cover_and_fill() {
        assert_eq!(
            compute_plan((400, 200), None, Some(100), FitMode::Contain),
            ResizePlan::Contain(200, 100)
        );
        assert_eq!(
            compute_plan((400, 200), Some(100), None, FitMode::Cover),
            ResizePlan::Contain(100, 50)
        );
        assert_eq!(
            compute_plan((400, 200), Some(100), Some(100), FitMode::Cover),
            ResizePlan::Cover(100, 100)
        );
        assert_eq!(
            compute_plan((400, 200), Some(100), Some(100), FitMode::Fill),
            ResizePlan::Fill(100, 100)
        );
        assert_eq!(
            compute_plan((400, 200), Some(100), Some(50), FitMode::Contain),
            ResizePlan::Contain(100, 50)
        );
    }

    #[test]
    fn accepts_width_and_height_together() {
        use clap::Parser;

        #[derive(clap::Parser, Debug)]
        struct ResizeCli {
            #[command(flatten)]
            args: ImgResizeArgs,
        }

        let parsed =
            ResizeCli::try_parse_from(["resize", "--width", "10", "--height", "20", "photo.png"])
                .unwrap();
        assert_eq!(parsed.args.width, Some(10));
        assert_eq!(parsed.args.height, Some(20));
        assert_eq!(parsed.args.paths, vec![PathBuf::from("photo.png")]);
    }

    #[test]
    fn preview_and_dry_run_do_not_write() {
        let dir = tmpdir("preview");
        let src = dir.join("photo.png");
        make_png(&src, 40, 20, [10, 20, 30]);
        let out = dir.join("out");

        let mut args = base_args(vec![src.clone()]);
        args.output = Some(out.clone());
        ImgResizeTool { args }.run(&test_ctx()).unwrap();
        assert!(!out.exists());
        assert_eq!(image::image_dimensions(&src).unwrap(), (40, 20));

        let mut args = base_args(vec![src.clone()]);
        args.output = Some(out.clone());
        args.apply = true;
        let mut ctx = test_ctx();
        ctx.dry_run = true;
        ImgResizeTool { args }.run(&ctx).unwrap();
        assert!(!out.exists());
        assert_eq!(image::image_dimensions(&src).unwrap(), (40, 20));
    }

    #[test]
    fn applies_in_place() {
        let dir = tmpdir("in-place");
        let src = dir.join("photo.png");
        make_png(&src, 40, 20, [10, 20, 30]);

        let mut args = base_args(vec![src.clone()]);
        args.apply = true;
        ImgResizeTool { args }.run(&test_ctx()).unwrap();

        assert_eq!(image::image_dimensions(&src).unwrap(), (20, 10));
    }

    #[test]
    fn output_dir_handles_name_collisions() {
        let dir = tmpdir("collision");
        let first_dir = dir.join("first");
        let second_dir = dir.join("second");
        fs::create_dir_all(&first_dir).unwrap();
        fs::create_dir_all(&second_dir).unwrap();

        let first = first_dir.join("photo.png");
        let second = second_dir.join("photo.png");
        make_png(&first, 40, 20, [255, 0, 0]);
        make_png(&second, 30, 10, [0, 255, 0]);

        let out = dir.join("out");
        let mut args = base_args(vec![first, second]);
        args.output = Some(out.clone());
        args.apply = true;
        ImgResizeTool { args }.run(&test_ctx()).unwrap();

        assert!(out.join("photo.png").is_file());
        assert!(out.join("photo-1.png").is_file());
    }

    #[test]
    fn copies_when_output_size_matches_source() {
        let dir = tmpdir("copy");
        let src = dir.join("photo.png");
        make_png(&src, 40, 20, [10, 20, 30]);
        let out = dir.join("out");

        let mut args = base_args(vec![src.clone()]);
        args.width = Some(40);
        args.output = Some(out.clone());
        args.apply = true;
        ImgResizeTool { args }.run(&test_ctx()).unwrap();

        let copied = out.join("photo.png");
        assert!(copied.is_file());
        assert_eq!(fs::read(&src).unwrap(), fs::read(copied).unwrap());
        assert_eq!(image::image_dimensions(&src).unwrap(), (40, 20));
    }

    #[test]
    fn corrupt_input_aborts_unless_continue_on_error() {
        let dir = tmpdir("corrupt");
        let good = dir.join("good.png");
        let bad = dir.join("bad.png");
        make_png(&good, 40, 20, [1, 2, 3]);
        fs::write(&bad, b"not an image").unwrap();
        let out = dir.join("out");

        let mut args = base_args(vec![good.clone(), bad.clone()]);
        args.output = Some(out.clone());
        args.apply = true;
        let error = ImgResizeTool { args }.run(&test_ctx()).unwrap_err();
        assert!(error.to_string().contains("could not be read"));
        assert!(!out.exists());
        assert_eq!(image::image_dimensions(&good).unwrap(), (40, 20));

        let mut args = base_args(vec![good, bad]);
        args.output = Some(out.clone());
        args.apply = true;
        let mut ctx = test_ctx();
        ctx.continue_on_error = true;
        ImgResizeTool { args }.run(&ctx).unwrap();

        assert!(out.join("good.png").is_file());
        assert!(!out.join("bad.png").exists());
    }

    #[test]
    fn collects_and_filters_extensions() {
        let dir = tmpdir("extensions");
        fs::write(dir.join("photo.PNG"), b"x").unwrap();
        fs::write(dir.join("notes.txt"), b"x").unwrap();

        let files = collect_images(
            std::slice::from_ref(&dir),
            false,
            std::slice::from_ref(&"PNG".to_string()),
        )
        .unwrap();
        assert_eq!(files, vec![dir.join("photo.PNG")]);

        let all = collect_images(std::slice::from_ref(&dir), false, &[]).unwrap();
        assert_eq!(all, vec![dir.join("photo.PNG")]);
    }

    #[test]
    fn rejects_animated_gif() {
        let dir = tmpdir("animated");
        let src = dir.join("anim.gif");
        make_animated_gif(&src);

        let mut args = base_args(vec![src]);
        args.width = Some(10);
        let error = ImgResizeTool { args }.run(&test_ctx()).unwrap_err();
        assert!(error.to_string().contains("could not be read"));
    }

    #[test]
    fn json_lines_are_valid() {
        let job = ImageJob {
            source: PathBuf::from("/tmp/a\"b\\c\n.png"),
            target: PathBuf::from("/tmp/out.png"),
            format: ImageFormat::Png,
            src_size: (40, 20),
            dst_size: (20, 10),
            plan: ResizePlan::Contain(20, 10),
            status: ResizeStatus::Planned,
            message: None,
        };
        let line = job_json_line(&job);
        assert!(!line.contains('\n'));
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["source"], "/tmp/a\"b\\c\n.png");
        assert_eq!(parsed["target"], "/tmp/out.png");
        assert_eq!(parsed["width"].as_u64(), Some(20));
        assert_eq!(parsed["height"].as_u64(), Some(10));
        assert_eq!(parsed["status"], "planned");

        let error = error_json_line(&PathBuf::from("/tmp/bad.png"), "decode failed\n");
        let parsed: serde_json::Value = serde_json::from_str(&error).unwrap();
        assert_eq!(parsed["status"], "error");
        assert_eq!(parsed["error"], "decode failed\n");
    }
}
