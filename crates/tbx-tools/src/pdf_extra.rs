//! PDF operations that are not part of the basic merge/split/compress suite:
//! extraction, rasterization, image-to-PDF conversion, OCR and sanitization.
//!
//! Commands follow the CLI conventions shared by the rest of `tbx`: previews
//! are the default, `--apply` performs the work, the global `--dry-run` always
//! wins, existing outputs are conflicts unless `--overwrite` is passed, and
//! optional external tools are detected at runtime with install hints.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, ValueEnum};
use image::{ImageFormat, RgbImage};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use serde_json::{json, Value};
use tbx_core::{json_ok, Context, Tool};

use crate::extract::{extract_document, ExtractEngine, ExtractOptions, ExtractedAsset};
use crate::pdf::{load_document, merge_documents};
use crate::util::{
    check_output, ensure_parent, human_bytes, parse_page_range, run_command, sibling_temp_path,
    temp_dir, which, write_atomic,
};

/// Warning returned by the tables extraction mode. No table engine is bundled.
pub const TABLES_WARNING: &str =
    "table extraction requires an external engine; no tables extracted";

/// Install hint shown when no PDF rasterizer is available.
pub const RENDERER_HINT: &str = "no PDF renderer found: install poppler (pdftoppm) or \
mupdf-tools (mutool), for example `brew install poppler` on macOS or \
`apt install poppler-utils` on Debian/Ubuntu; alternatively set TBX_PDFTOPPM \
or TBX_MUTOOL to the binary path";

/// Install hint shown when no OCR engine is available.
pub const OCR_HINT: &str = "no OCR engine found: install ocrmypdf (preferred) or \
tesseract with poppler-utils (pdftoppm), for example `brew install ocrmypdf` or \
`apt install tesseract-ocr poppler-utils`";

const JPEG_QUALITY: u8 = 90;
const OCR_DPI: u32 = 300;
const PDF_MAX_PAGE_POINTS: f32 = 14400.0;
const PAGE_SCALE: f32 = 0.75; // pixels at 96 dpi -> points at 72 dpi

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn preview_note(ctx: &Context) {
    if !ctx.quiet {
        ctx.say("--apply is ignored because --dry-run is active; nothing will be written.");
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string())
}

fn save_document_atomic(document: &mut Document, path: &Path) -> Result<()> {
    ensure_parent(path)?;
    let temp = sibling_temp_path(path);
    let result = document
        .save(&temp)
        .with_context(|| format!("failed to write {}", temp.display()))
        .and_then(|_| {
            fs::rename(&temp, path).with_context(|| format!("failed to replace {}", path.display()))
        });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn command_failure(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        format!("exit status {}", output.status)
    } else {
        format!("{detail} ({})", output.status)
    }
}

fn resolve_object<'a>(object: &'a Object, document: &'a Document) -> Option<&'a Object> {
    let mut current = object;
    for _ in 0..16 {
        match current {
            Object::Reference(id) => current = document.objects.get(id)?,
            other => return Some(other),
        }
    }
    None
}

fn name_is(object: &Object, expected: &[u8]) -> bool {
    object
        .as_name()
        .map(|name| name == expected)
        .unwrap_or(false)
}

fn resolved_target(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = fs::canonicalize(path) {
        return Some(canonical);
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent).ok()?;
    let name = path.file_name()?;
    Some(parent.join(name))
}

fn same_target(first: &Path, second: &Path) -> bool {
    match (resolved_target(first), resolved_target(second)) {
        (Some(first), Some(second)) => first == second,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// pdf extract
// ---------------------------------------------------------------------------

#[derive(Args, Debug, Clone)]
pub struct PdfExtractArgs {
    /// Input PDF file
    #[arg(value_name = "DOC")]
    pub input: PathBuf,

    /// Output directory; with --apply writes <stem>.txt, <stem>.json and embedded images
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<PathBuf>,

    /// Page selection, e.g. 1-3 or 1,3,5
    #[arg(long, value_name = "SPEC")]
    pub pages: Option<String>,

    /// Extract page text (default when no mode flag is given)
    #[arg(long)]
    pub text: bool,

    /// Extract embedded images
    #[arg(long)]
    pub images: bool,

    /// Extract document metadata as JSON
    #[arg(long)]
    pub metadata: bool,

    /// Extract tables (requires an external engine; reports a warning and no tables)
    #[arg(long)]
    pub tables: bool,

    /// Extract embedded assets (alias for --images)
    #[arg(long)]
    pub assets: bool,

    /// Write files when --output is given (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite existing output files
    #[arg(long)]
    pub overwrite: bool,
}

impl PdfExtractArgs {
    fn wants_text(&self) -> bool {
        self.text || !(self.text || self.images || self.metadata || self.tables || self.assets)
    }

    fn wants_images(&self) -> bool {
        self.images || self.assets
    }
}

pub struct PdfExtractTool {
    pub args: PdfExtractArgs,
}

impl Tool for PdfExtractTool {
    fn name(&self) -> &'static str {
        "pdf extract"
    }

    fn description(&self) -> &'static str {
        "Extract text, metadata, embedded images or table information from a PDF"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        extract(&self.args, ctx)
    }
}

struct PlannedFile {
    path: PathBuf,
    kind: &'static str,
}

fn extraction_warnings(wants_tables: bool) -> Vec<String> {
    if wants_tables {
        vec![TABLES_WARNING.to_string()]
    } else {
        Vec::new()
    }
}

fn media_extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        "image/svg+xml" => Some("svg"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

fn asset_file_name(asset: &ExtractedAsset, index: usize, used: &mut HashSet<String>) -> String {
    let source = asset.name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let mut name: String = source
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    while name.starts_with('.') {
        name.remove(0);
    }
    if name.is_empty() {
        name = format!("asset-{}", index + 1);
    }
    if !name.contains('.') {
        if let Some(extension) = media_extension(&asset.media_type) {
            name.push('.');
            name.push_str(extension);
        }
    }
    if used.insert(name.clone()) {
        return name;
    }
    let (stem, extension) = match name.rfind('.') {
        Some(position) => (&name[..position], &name[position..]),
        None => (name.as_str(), ""),
    };
    let mut counter = 2;
    loop {
        let candidate = format!("{stem}-{counter}{extension}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        counter += 1;
    }
}

fn metadata_json(document: &crate::extract::ExtractedDocument) -> Vec<u8> {
    let mut bytes =
        serde_json::to_vec_pretty(&document.to_json()).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');
    bytes
}

fn extract(args: &PdfExtractArgs, ctx: &Context) -> Result<()> {
    if !args.input.is_file() {
        bail!("{} does not exist or is not a file", args.input.display());
    }
    let wants_text = args.wants_text();
    let wants_images = args.wants_images();
    let wants_metadata = args.metadata;
    let wants_tables = args.tables;
    let applied = args.apply && !ctx.dry_run;
    let mut warnings = extraction_warnings(wants_tables);

    let extracted = if wants_text || wants_images || wants_metadata {
        let options = ExtractOptions {
            pages: args.pages.clone(),
            ocr: false,
            ocr_lang: "eng".to_string(),
            engine: ExtractEngine::Auto,
            assets: wants_images,
        };
        let document = extract_document(&args.input, &options)?;
        for warning in &document.warnings {
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }
        Some(document)
    } else {
        None
    };

    let dir = args.output.as_deref();
    if let Some(path) = dir {
        if path.exists() && !path.is_dir() {
            bail!("--output '{}' is not a directory", path.display());
        }
    }

    let stem = file_stem(&args.input);
    let mut planned: Vec<PlannedFile> = Vec::new();
    if let Some(dir) = dir {
        if wants_text {
            planned.push(PlannedFile {
                path: dir.join(format!("{stem}.txt")),
                kind: "text",
            });
            planned.push(PlannedFile {
                path: dir.join(format!("{stem}.json")),
                kind: "metadata",
            });
        } else if wants_metadata {
            planned.push(PlannedFile {
                path: dir.join(format!("{stem}.json")),
                kind: "metadata",
            });
        }
        if wants_images {
            if let Some(document) = &extracted {
                let mut used = HashSet::new();
                for (index, asset) in document.assets.iter().enumerate() {
                    let name = asset_file_name(asset, index, &mut used);
                    planned.push(PlannedFile {
                        path: dir.join(name),
                        kind: "image",
                    });
                }
            }
        }
        if !args.overwrite {
            for file in &planned {
                if file.path.exists() {
                    bail!(
                        "{} already exists (use --overwrite to replace it)",
                        file.path.display()
                    );
                }
            }
        }
    }

    let mut written: Vec<(PathBuf, &'static str, Option<usize>)> = Vec::new();
    if applied && !planned.is_empty() {
        let dir = dir.expect("planned files imply an output directory");
        fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
        if let Some(document) = &extracted {
            if wants_text {
                let target = dir.join(format!("{stem}.txt"));
                write_atomic(&target, document.markdown.as_bytes())?;
                written.push((target, "text", Some(document.markdown.len())));
            }
            if wants_text || wants_metadata {
                let target = dir.join(format!("{stem}.json"));
                let bytes = metadata_json(document);
                write_atomic(&target, &bytes)?;
                written.push((target, "metadata", Some(bytes.len())));
            }
            if wants_images {
                let mut used = HashSet::new();
                for (index, asset) in document.assets.iter().enumerate() {
                    let name = asset_file_name(asset, index, &mut used);
                    let target = dir.join(name);
                    write_atomic(&target, &asset.data)?;
                    written.push((target, "image", Some(asset.data.len())));
                }
            }
        }
    }

    let modes: Vec<&str> = {
        let mut modes = Vec::new();
        if wants_text {
            modes.push("text");
        }
        if wants_images {
            modes.push("images");
        }
        if wants_metadata {
            modes.push("metadata");
        }
        if wants_tables {
            modes.push("tables");
        }
        modes
    };
    let status = if dir.is_some() {
        if applied {
            if written.is_empty() {
                "empty"
            } else {
                "written"
            }
        } else {
            "planned"
        }
    } else {
        "stdout"
    };

    if ctx.json {
        let mut value = json!({
            "operation": "extract",
            "input": args.input.to_string_lossy(),
            "modes": modes,
            "warnings": warnings,
            "tables": [],
            "status": status,
        });
        if let Some(dir) = dir {
            value["output"] = json!(dir.to_string_lossy());
            let files: Vec<Value> = if applied {
                written
                    .iter()
                    .map(|(path, kind, bytes)| {
                        let mut item = json!({"path": path.to_string_lossy(), "kind": kind});
                        if let Some(bytes) = bytes {
                            item["bytes"] = json!(bytes);
                        }
                        item
                    })
                    .collect()
            } else {
                planned
                    .iter()
                    .map(|file| json!({"path": file.path.to_string_lossy(), "kind": file.kind}))
                    .collect()
            };
            value["files"] = Value::Array(files);
        }
        if let Some(document) = &extracted {
            if wants_text && dir.is_none() {
                value["text"] = json!(document.markdown);
            }
            if wants_metadata {
                value["metadata"] = document.to_json();
            }
            if wants_images {
                let mut used = HashSet::new();
                let images: Vec<Value> = document
                    .assets
                    .iter()
                    .enumerate()
                    .map(|(index, asset)| {
                        let name = asset_file_name(asset, index, &mut used);
                        let mut item = json!({
                            "name": name,
                            "media_type": asset.media_type.clone(),
                            "bytes": asset.data.len(),
                        });
                        if let Some(dir) = dir {
                            item["path"] = json!(dir.join(&name).to_string_lossy());
                        }
                        item
                    })
                    .collect();
                value["images"] = Value::Array(images);
            }
        }
        json_ok(&value);
        return Ok(());
    }

    let raw_text_only =
        dir.is_none() && wants_text && !wants_images && !wants_metadata && !wants_tables;
    for warning in &warnings {
        if raw_text_only {
            if !ctx.quiet {
                eprintln!("warning: {warning}");
            }
        } else {
            ctx.say(&format!("warning: {warning}"));
        }
    }

    if applied && dir.is_some() {
        if written.is_empty() {
            if wants_tables {
                ctx.say("No tables extracted.");
            }
            if wants_images && !planned.iter().any(|file| file.kind == "image") {
                ctx.say("No embedded images found.");
            }
            ctx.say("No files were written.");
        } else {
            for (path, kind, bytes) in &written {
                let size = bytes
                    .map(|bytes| format!(", {bytes} bytes"))
                    .unwrap_or_default();
                ctx.say(&format!("[written] {} ({kind}{size})", path.display()));
            }
            if wants_tables {
                ctx.say("No tables extracted.");
            }
        }
        return Ok(());
    }

    if let Some(dir) = dir {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        for file in &planned {
            ctx.say(&format!(
                "[planned] {} ({})",
                file.path.display(),
                file.kind
            ));
        }
        if planned.is_empty() {
            if wants_tables {
                ctx.say("No tables extracted.");
            }
            if wants_images {
                ctx.say("No embedded images found.");
            }
            ctx.say(&format!("Nothing to write to {}.", dir.display()));
        } else {
            ctx.say("Preview only: no files were written. Use --apply to write.");
        }
        return Ok(());
    }

    let Some(document) = &extracted else {
        if wants_tables {
            ctx.say("No tables extracted.");
        }
        return Ok(());
    };

    if raw_text_only {
        ctx.say(document.markdown.trim_end());
        return Ok(());
    }
    if wants_text {
        ctx.say("== text ==");
        ctx.say(document.markdown.trim_end());
    }
    if wants_metadata {
        ctx.say("== metadata ==");
        let metadata =
            serde_json::to_string_pretty(&document.to_json()).unwrap_or_else(|_| "{}".to_string());
        ctx.say(&metadata);
    }
    if wants_images {
        ctx.say("== images ==");
        if document.assets.is_empty() {
            ctx.say("No embedded images found.");
        } else {
            let mut used = HashSet::new();
            for (index, asset) in document.assets.iter().enumerate() {
                let name = asset_file_name(asset, index, &mut used);
                ctx.say(&format!(
                    "{name}\t{}\t{} bytes",
                    asset.media_type,
                    asset.data.len()
                ));
            }
        }
    }
    if wants_tables {
        ctx.say("== tables ==");
        ctx.say("No tables extracted.");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// pdf to-img
// ---------------------------------------------------------------------------

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToImgFormat {
    Png,
    Jpeg,
    Webp,
}

impl ToImgFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    fn render_extension(self) -> &'static str {
        match self {
            Self::Png | Self::Webp => "png",
            Self::Jpeg => "jpg",
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct PdfToImgArgs {
    /// Input PDF file
    #[arg(value_name = "PDF")]
    pub input: PathBuf,

    /// Output directory for page images
    #[arg(short, long, value_name = "DIR")]
    pub output: PathBuf,

    /// Rasterization resolution in dots per inch
    #[arg(long, default_value_t = 150, value_name = "DPI")]
    pub dpi: u32,

    /// Output image format
    #[arg(long, value_enum, default_value = "png")]
    pub format: ToImgFormat,

    /// Page selection, e.g. 1-5 or 1,3
    #[arg(long, value_name = "SPEC")]
    pub pages: Option<String>,

    /// Actually render the pages (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite existing page images
    #[arg(long)]
    pub overwrite: bool,
}

pub struct PdfToImgTool {
    pub args: PdfToImgArgs,
}

impl Tool for PdfToImgTool {
    fn name(&self) -> &'static str {
        "pdf to-img"
    }

    fn description(&self) -> &'static str {
        "Rasterize PDF pages to PNG, JPEG or WebP images"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        to_img(&self.args, ctx)
    }
}

#[derive(Debug, Clone)]
enum Renderer {
    Pdftoppm(PathBuf),
    Mutool(PathBuf),
}

impl Renderer {
    fn label(&self) -> &'static str {
        match self {
            Self::Pdftoppm(_) => "pdftoppm",
            Self::Mutool(_) => "mutool",
        }
    }

    fn program(&self) -> &Path {
        match self {
            Self::Pdftoppm(program) | Self::Mutool(program) => program,
        }
    }
}

fn detect_renderer() -> Option<Renderer> {
    if let Some(path) = std::env::var_os("TBX_PDFTOPPM") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(Renderer::Pdftoppm(path));
        }
    }
    if let Some(path) = which("pdftoppm") {
        return Some(Renderer::Pdftoppm(path));
    }
    if let Some(path) = std::env::var_os("TBX_MUTOOL") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(Renderer::Mutool(path));
        }
    }
    which("mutool").map(Renderer::Mutool)
}

fn zero_pad_width(total: usize) -> usize {
    let mut width = 1;
    let mut remaining = total;
    while remaining >= 10 {
        width += 1;
        remaining /= 10;
    }
    width
}

fn page_file_name(stem: &str, page: usize, width: usize, extension: &str) -> String {
    format!("{stem}-{page:0width$}.{extension}")
}

fn page_plan(spec: Option<&str>, total_pages: usize) -> Result<Vec<usize>> {
    if total_pages == 0 {
        bail!("the PDF contains no pages");
    }
    match spec {
        Some(spec) => parse_page_range(spec, total_pages),
        None => Ok((1..=total_pages).collect()),
    }
}

fn contiguous_runs(pages: &[usize]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut iter = pages.iter().copied();
    let Some(first) = iter.next() else {
        return runs;
    };
    let (mut start, mut previous) = (first, first);
    for page in iter {
        if page == previous + 1 {
            previous = page;
        } else {
            runs.push((start, previous));
            start = page;
            previous = page;
        }
    }
    runs.push((start, previous));
    runs
}

fn pdftoppm_args(
    dpi: u32,
    format: ToImgFormat,
    start: usize,
    end: usize,
    input: &Path,
    prefix: &Path,
) -> Vec<OsString> {
    let format_flag = match format {
        ToImgFormat::Png | ToImgFormat::Webp => "-png",
        ToImgFormat::Jpeg => "-jpeg",
    };
    vec![
        OsString::from("-r"),
        OsString::from(dpi.to_string()),
        OsString::from(format_flag),
        OsString::from("-f"),
        OsString::from(start.to_string()),
        OsString::from("-l"),
        OsString::from(end.to_string()),
        input.as_os_str().to_os_string(),
        prefix.as_os_str().to_os_string(),
    ]
}

fn mutool_args(dpi: u32, start: usize, end: usize, input: &Path, prefix: &Path) -> Vec<OsString> {
    let mut pattern = prefix.as_os_str().to_os_string();
    pattern.push("-%d.png");
    let pages = if start == end {
        start.to_string()
    } else {
        format!("{start}-{end}")
    };
    vec![
        OsString::from("draw"),
        OsString::from("-r"),
        OsString::from(dpi.to_string()),
        OsString::from("-o"),
        pattern,
        input.as_os_str().to_os_string(),
        OsString::from(pages),
    ]
}

fn encode_jpeg_rgb(image: &RgbImage) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY);
    encoder
        .encode_image(image)
        .context("failed to encode image as JPEG")?;
    Ok(bytes)
}

fn encode_webp_rgb(image: &RgbImage) -> Result<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, ImageFormat::WebP)
        .context("failed to encode image as WebP")?;
    Ok(cursor.into_inner())
}

fn render_page_bytes(rendered: &Path, format: ToImgFormat) -> Result<Vec<u8>> {
    let data = fs::read(rendered)
        .with_context(|| format!("failed to read rendered page {}", rendered.display()))?;
    if rendered
        .extension()
        .and_then(|extension| extension.to_str())
        == Some(format.extension())
    {
        return Ok(data);
    }
    let image = image::load_from_memory(&data)
        .with_context(|| format!("failed to decode rendered page {}", rendered.display()))?
        .to_rgb8();
    match format {
        ToImgFormat::Jpeg => encode_jpeg_rgb(&image),
        ToImgFormat::Webp => encode_webp_rgb(&image),
        ToImgFormat::Png => Ok(data),
    }
}

fn render_pages(
    renderer: &Renderer,
    input: &Path,
    dpi: u32,
    format: ToImgFormat,
    start: usize,
    end: usize,
    work: &Path,
) -> Result<Vec<(usize, PathBuf)>> {
    let prefix = work.join(format!("render-{start}-{end}"));
    let mut command = Command::new(renderer.program());
    let output = match renderer {
        Renderer::Pdftoppm(_) => {
            command.args(pdftoppm_args(dpi, format, start, end, input, &prefix));
            run_command(&mut command, renderer.label())?
        }
        Renderer::Mutool(_) => {
            command.args(mutool_args(dpi, start, end, input, &prefix));
            run_command(&mut command, renderer.label())?
        }
    };
    if !output.status.success() {
        bail!(
            "{} failed for pages {start}-{end}: {}",
            renderer.label(),
            command_failure(&output)
        );
    }
    let rendered_extension = match renderer {
        Renderer::Pdftoppm(_) => format.render_extension(),
        Renderer::Mutool(_) => "png",
    };
    // pdftoppm zero-pads page numbers based on the document's page count
    // (for example `prefix-01.png`), while mutool does not. Match rendered
    // files by prefix and numeric suffix instead of assuming a padding width.
    let prefix_name = prefix
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("internal error: invalid render prefix"))?;
    let suffix = format!(".{rendered_extension}");
    let mut rendered = Vec::new();
    for entry in fs::read_dir(work)
        .with_context(|| format!("failed to read temporary directory {}", work.display()))?
    {
        let entry = entry.with_context(|| format!("failed to read {}", work.display()))?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(rest) = name
            .strip_prefix(prefix_name)
            .and_then(|rest| rest.strip_prefix('-'))
        else {
            continue;
        };
        let Some(number) = rest.strip_suffix(&suffix) else {
            continue;
        };
        let Ok(page) = number.parse::<usize>() else {
            continue;
        };
        if (start..=end).contains(&page) {
            rendered.push((page, path));
        }
    }
    rendered.sort_by_key(|(page, _)| *page);
    for page in start..=end {
        if !rendered.iter().any(|(candidate, _)| *candidate == page) {
            bail!(
                "{} did not produce a page image for page {page}",
                renderer.label()
            );
        }
    }
    rendered.dedup_by_key(|(page, _)| *page);
    Ok(rendered)
}

fn to_img(args: &PdfToImgArgs, ctx: &Context) -> Result<()> {
    if args.dpi == 0 || args.dpi > 4800 {
        bail!("--dpi must be between 1 and 4800 (got {})", args.dpi);
    }
    let document = load_document(&args.input)?;
    let total = document.get_pages().len();
    let pages = page_plan(args.pages.as_deref(), total)?;
    let renderer = detect_renderer().ok_or_else(|| anyhow!(RENDERER_HINT))?;
    if args.output.exists() && !args.output.is_dir() {
        bail!("--output '{}' is not a directory", args.output.display());
    }
    let stem = file_stem(&args.input);
    let width = zero_pad_width(total);
    let targets: Vec<(usize, PathBuf)> = pages
        .iter()
        .map(|page| {
            (
                *page,
                args.output
                    .join(page_file_name(&stem, *page, width, args.format.extension())),
            )
        })
        .collect();
    if !args.overwrite {
        for (_, target) in &targets {
            if target.exists() {
                bail!(
                    "{} already exists (use --overwrite to replace it)",
                    target.display()
                );
            }
        }
    }
    let applied = args.apply && !ctx.dry_run;
    if !applied {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        if ctx.json {
            for (page, target) in &targets {
                json_ok(&json!({
                    "operation": "to-img",
                    "input": args.input.to_string_lossy(),
                    "output": target.to_string_lossy(),
                    "page": page,
                    "dpi": args.dpi,
                    "format": args.format.as_str(),
                    "renderer": renderer.label(),
                    "status": "planned",
                }));
            }
        } else {
            for (page, target) in &targets {
                ctx.say(&format!(
                    "[planned] {} page {page} -> {} ({} dpi, {}, {})",
                    args.input.display(),
                    target.display(),
                    args.dpi,
                    args.format.as_str(),
                    renderer.label()
                ));
            }
            ctx.say("Preview only: no files were written. Use --apply to rasterize.");
        }
        return Ok(());
    }

    fs::create_dir_all(&args.output)
        .with_context(|| format!("failed to create {}", args.output.display()))?;
    let work = temp_dir("pdf-to-img");
    fs::create_dir_all(&work).with_context(|| format!("failed to create {}", work.display()))?;
    let result = (|| -> Result<Vec<(usize, PathBuf, usize)>> {
        let mut written = Vec::new();
        for (start, end) in contiguous_runs(&pages) {
            let rendered = render_pages(
                &renderer,
                &args.input,
                args.dpi,
                args.format,
                start,
                end,
                &work,
            )?;
            for (page, path) in rendered {
                let bytes = render_page_bytes(&path, args.format)?;
                let (_, target) = targets
                    .iter()
                    .find(|(candidate, _)| *candidate == page)
                    .ok_or_else(|| anyhow!("internal error: no output target for page {page}"))?;
                write_atomic(target, &bytes)?;
                written.push((page, target.clone(), bytes.len()));
                let _ = fs::remove_file(&path);
            }
        }
        Ok(written)
    })();
    let _ = fs::remove_dir_all(&work);
    let written = result?;

    if ctx.json {
        for (page, target, bytes) in &written {
            json_ok(&json!({
                "operation": "to-img",
                "input": args.input.to_string_lossy(),
                "output": target.to_string_lossy(),
                "page": page,
                "dpi": args.dpi,
                "format": args.format.as_str(),
                "renderer": renderer.label(),
                "status": "written",
                "bytes": bytes,
            }));
        }
    } else {
        for (page, target, bytes) in &written {
            ctx.say(&format!(
                "[written] {} page {page} -> {} ({})",
                args.input.display(),
                target.display(),
                human_bytes(*bytes as u64)
            ));
        }
        ctx.say(&format!(
            "Rendered {} page(s) with {} at {} dpi.",
            written.len(),
            renderer.label(),
            args.dpi
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// img-to-pdf (also exposed as `tbx pdf img-to-pdf`)
// ---------------------------------------------------------------------------

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSize {
    Auto,
    A4,
    Letter,
}

impl PageSize {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::A4 => "a4",
            Self::Letter => "letter",
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct ImgToPdfArgs {
    /// Input images (one PDF page per image, in the order given)
    #[arg(required = true, value_name = "IMAGES")]
    pub images: Vec<PathBuf>,

    /// Output PDF file
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Page size: auto uses the image dimensions at 72 dpi, a4 and letter are fixed
    #[arg(long, value_enum, default_value = "auto")]
    pub page_size: PageSize,

    /// Actually write the PDF (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite the output if it exists
    #[arg(long)]
    pub overwrite: bool,
}

pub struct ImgToPdfTool {
    pub args: ImgToPdfArgs,
}

impl Tool for ImgToPdfTool {
    fn name(&self) -> &'static str {
        "img-to-pdf"
    }

    fn description(&self) -> &'static str {
        "Build a PDF with one image per page"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        img_to_pdf(&self.args, ctx)
    }
}

fn supported_image_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Gif
            | ImageFormat::Bmp
            | ImageFormat::Tiff
            | ImageFormat::WebP
            | ImageFormat::Ico
    )
}

fn image_dimensions(path: &Path) -> Result<(u32, u32)> {
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("failed to open image {}", path.display()))?;
    let reader = reader
        .with_guessed_format()
        .with_context(|| format!("failed to detect the image format of {}", path.display()))?;
    let format = reader
        .format()
        .ok_or_else(|| anyhow!("unrecognized image format for {}", path.display()))?;
    if !supported_image_format(format) {
        bail!(
            "unsupported image format {format:?} for {} (supported: PNG, JPEG, GIF, BMP, TIFF, WebP, ICO)",
            path.display()
        );
    }
    let (width, height) = reader
        .into_dimensions()
        .with_context(|| format!("failed to read image dimensions of {}", path.display()))?;
    if width == 0 || height == 0 {
        bail!("{} has zero dimensions", path.display());
    }
    Ok((width, height))
}

fn load_rgb_image(path: &Path) -> Result<RgbImage> {
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("failed to open image {}", path.display()))?;
    let reader = reader
        .with_guessed_format()
        .with_context(|| format!("failed to detect the image format of {}", path.display()))?;
    let format = reader
        .format()
        .ok_or_else(|| anyhow!("unrecognized image format for {}", path.display()))?;
    if !supported_image_format(format) {
        bail!(
            "unsupported image format {format:?} for {} (supported: PNG, JPEG, GIF, BMP, TIFF, WebP, ICO)",
            path.display()
        );
    }
    let image = reader
        .decode()
        .with_context(|| format!("failed to decode image {}", path.display()))?;
    if image.width() == 0 || image.height() == 0 {
        bail!("{} has zero dimensions", path.display());
    }
    Ok(image.to_rgb8())
}

fn page_size_points(size: PageSize, width: u32, height: u32) -> (f32, f32) {
    match size {
        PageSize::A4 => (595.0, 842.0),
        PageSize::Letter => (612.0, 792.0),
        PageSize::Auto => {
            let (width, height) = (width as f32, height as f32);
            let mut scale = PAGE_SCALE;
            if width * scale > PDF_MAX_PAGE_POINTS || height * scale > PDF_MAX_PAGE_POINTS {
                scale = (PDF_MAX_PAGE_POINTS / width).min(PDF_MAX_PAGE_POINTS / height);
            }
            (width * scale, height * scale)
        }
    }
}

fn fit_rect(
    image_width: u32,
    image_height: u32,
    page_width: f32,
    page_height: f32,
) -> (f32, f32, f32, f32) {
    let image_width = image_width as f32;
    let image_height = image_height as f32;
    let scale = (page_width / image_width).min(page_height / image_height);
    let width = image_width * scale;
    let height = image_height * scale;
    (
        (page_width - width) / 2.0,
        (page_height - height) / 2.0,
        width,
        height,
    )
}

fn build_image_pdf(images: &[PathBuf], page_size: PageSize) -> Result<Document> {
    if images.is_empty() {
        bail!("at least one image is required");
    }
    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let catalog_id = document.new_object_id();
    let mut page_ids = Vec::with_capacity(images.len());

    for path in images {
        let rgb = load_rgb_image(path)?;
        let width = rgb.width();
        let height = rgb.height();
        let jpeg = encode_jpeg_rgb(&rgb)?;
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => width,
                "Height" => height,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpeg,
        ));
        let (page_width, page_height) = page_size_points(page_size, width, height);
        let (x, y, draw_width, draw_height) = fit_rect(width, height, page_width, page_height);
        let content =
            format!("q {draw_width:.4} 0 0 {draw_height:.4} {x:.4} {y:.4} cm /Im0 Do Q\n");
        let content_id = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Real(page_width),
                Object::Real(page_height),
            ],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im0" => image_id },
            },
            "Contents" => content_id,
        });
        page_ids.push(page_id);
    }

    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => page_ids.len() as u32,
        }),
    );
    document.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }),
    );
    document.trailer.set("Root", catalog_id);
    document.renumber_objects();
    Ok(document)
}

fn img_to_pdf(args: &ImgToPdfArgs, ctx: &Context) -> Result<()> {
    if args.images.is_empty() {
        bail!("at least one image is required");
    }
    for path in &args.images {
        if !path.is_file() {
            bail!("{} does not exist or is not an image file", path.display());
        }
        if same_target(path, &args.output) {
            bail!(
                "--output '{}' would overwrite input image {}; choose another output path",
                args.output.display(),
                path.display()
            );
        }
    }
    if args.output.is_dir() {
        bail!("--output '{}' is a directory", args.output.display());
    }
    check_output(&args.output, args.overwrite)?;

    let applied = args.apply && !ctx.dry_run;
    if applied {
        let mut document = build_image_pdf(&args.images, args.page_size)?;
        save_document_atomic(&mut document, &args.output)?;
    } else {
        // Preview: validate the inputs without decoding the full images.
        for path in &args.images {
            image_dimensions(path)?;
        }
    }
    let bytes = if applied {
        fs::metadata(&args.output).map(|meta| meta.len()).ok()
    } else {
        None
    };
    let status = if applied { "written" } else { "planned" };

    if ctx.json {
        let mut value = json!({
            "operation": "img-to-pdf",
            "inputs": args.images.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>(),
            "output": args.output.to_string_lossy(),
            "pages": args.images.len(),
            "page_size": args.page_size.as_str(),
            "status": status,
        });
        if let Some(bytes) = bytes {
            value["bytes"] = json!(bytes);
        }
        json_ok(&value);
    } else if applied {
        ctx.say(&format!(
            "Wrote {} ({} page(s), {}).",
            args.output.display(),
            args.images.len(),
            human_bytes(bytes.unwrap_or(0))
        ));
    } else {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        ctx.say(&format!(
            "[planned] {} image(s) -> {} ({} page(s), page size: {})",
            args.images.len(),
            args.output.display(),
            args.images.len(),
            args.page_size.as_str()
        ));
        ctx.say("Preview only: no file was written. Use --apply to create the PDF.");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// pdf ocr
// ---------------------------------------------------------------------------

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrEngine {
    Auto,
    Ocrmypdf,
    Tesseract,
}

#[derive(Args, Debug, Clone)]
pub struct PdfOcrArgs {
    /// Input PDF file (for example a scanned PDF)
    #[arg(value_name = "PDF")]
    pub input: PathBuf,

    /// Output searchable PDF (must differ from the input)
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// OCR language(s), for example eng, fra or fra+eng
    #[arg(long, default_value = "eng", value_name = "LANGS")]
    pub lang: String,

    /// OCR engine to use
    #[arg(long, value_enum, default_value = "auto")]
    pub engine: OcrEngine,

    /// Actually run OCR (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite the output if it exists
    #[arg(long)]
    pub overwrite: bool,
}

pub struct PdfOcrTool {
    pub args: PdfOcrArgs,
}

impl Tool for PdfOcrTool {
    fn name(&self) -> &'static str {
        "pdf ocr"
    }

    fn description(&self) -> &'static str {
        "Produce a searchable PDF using ocrmypdf or tesseract"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        ocr(&self.args, ctx)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedOcrEngine {
    Ocrmypdf,
    Tesseract,
}

impl SelectedOcrEngine {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ocrmypdf => "ocrmypdf",
            Self::Tesseract => "tesseract",
        }
    }
}

fn select_ocr_engine(
    requested: OcrEngine,
    available: impl Fn(&str) -> bool,
) -> Result<SelectedOcrEngine> {
    let has_ocrmypdf = available("ocrmypdf");
    let has_tesseract = available("tesseract");
    let has_pdftoppm = available("pdftoppm");
    match requested {
        OcrEngine::Auto => {
            if has_ocrmypdf {
                Ok(SelectedOcrEngine::Ocrmypdf)
            } else if has_tesseract && has_pdftoppm {
                Ok(SelectedOcrEngine::Tesseract)
            } else {
                bail!(OCR_HINT)
            }
        }
        OcrEngine::Ocrmypdf => {
            if has_ocrmypdf {
                Ok(SelectedOcrEngine::Ocrmypdf)
            } else {
                bail!(
                    "ocrmypdf was requested but was not found on PATH; install it with \
`pipx install ocrmypdf` or `brew install ocrmypdf`, or pass --engine tesseract"
                )
            }
        }
        OcrEngine::Tesseract => {
            let mut missing = Vec::new();
            if !has_tesseract {
                missing.push("tesseract");
            }
            if !has_pdftoppm {
                missing.push("pdftoppm (poppler-utils)");
            }
            if missing.is_empty() {
                Ok(SelectedOcrEngine::Tesseract)
            } else {
                bail!(
                    "tesseract OCR requires {} on PATH; install tesseract and poppler-utils \
(for example `apt install tesseract-ocr poppler-utils`), or use --engine ocrmypdf",
                    missing.join(" and ")
                )
            }
        }
    }
}

fn ocrmypdf_args(language: &str, input: &Path, output: &Path) -> Vec<OsString> {
    vec![
        OsString::from("--skip-text"),
        OsString::from("--quiet"),
        OsString::from("--output-type"),
        OsString::from("pdf"),
        OsString::from("--language"),
        OsString::from(language),
        input.as_os_str().to_os_string(),
        output.as_os_str().to_os_string(),
    ]
}

fn pdftoppm_ocr_args(dpi: u32, input: &Path, prefix: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-r"),
        OsString::from(dpi.to_string()),
        OsString::from("-png"),
        input.as_os_str().to_os_string(),
        prefix.as_os_str().to_os_string(),
    ]
}

fn tesseract_pdf_args(language: &str, image: &Path, output_prefix: &Path) -> Vec<OsString> {
    vec![
        image.as_os_str().to_os_string(),
        output_prefix.as_os_str().to_os_string(),
        OsString::from("-l"),
        OsString::from(language),
        OsString::from("pdf"),
    ]
}

fn collect_rendered_pages(dir: &Path, extension: &str) -> Result<Vec<(u32, PathBuf)>> {
    let mut pages = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.eq_ignore_ascii_case(extension))
            != Some(true)
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let digits: String = stem
            .chars()
            .rev()
            .take_while(|character| character.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if digits.is_empty() {
            continue;
        }
        if let Ok(number) = digits.parse::<u32>() {
            pages.push((number, path));
        }
    }
    pages.sort_by(|first, second| first.0.cmp(&second.0).then_with(|| first.1.cmp(&second.1)));
    pages.dedup_by_key(|(number, _)| *number);
    Ok(pages)
}

fn merge_ocr_pdfs(paths: &[PathBuf]) -> Result<Document> {
    let mut documents = Vec::with_capacity(paths.len());
    for path in paths {
        documents.push(
            load_document(path)
                .with_context(|| format!("failed to read OCR page PDF {}", path.display()))?,
        );
    }
    merge_documents(documents)
}

fn ocr(args: &PdfOcrArgs, ctx: &Context) -> Result<()> {
    if !args.input.is_file() {
        bail!("{} does not exist or is not a file", args.input.display());
    }
    if args.lang.trim().is_empty() {
        bail!("--lang must not be empty");
    }
    if same_target(&args.input, &args.output) {
        bail!("--output must differ from the input PDF; OCR writes a new searchable file");
    }
    if args.output.is_dir() {
        bail!("--output '{}' is a directory", args.output.display());
    }
    check_output(&args.output, args.overwrite)?;
    let engine = select_ocr_engine(args.engine, |name| which(name).is_some())?;
    let document = load_document(&args.input)?;
    let pages = document.get_pages().len();
    if pages == 0 {
        bail!("{} contains no pages", args.input.display());
    }
    let applied = args.apply && !ctx.dry_run;

    if !applied {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        if ctx.json {
            json_ok(&json!({
                "operation": "ocr",
                "input": args.input.to_string_lossy(),
                "output": args.output.to_string_lossy(),
                "pages": pages,
                "language": args.lang,
                "engine": engine.as_str(),
                "status": "planned",
            }));
        } else {
            ctx.say(&format!(
                "[planned] OCR {} -> {} ({pages} page(s), language {}, engine {})",
                args.input.display(),
                args.output.display(),
                args.lang,
                engine.as_str()
            ));
            ctx.say("Preview only: no file was written. Use --apply to run OCR.");
        }
        return Ok(());
    }

    let work = temp_dir("pdf-ocr");
    if let Err(error) = fs::create_dir_all(&work) {
        let _ = fs::remove_dir_all(&work);
        return Err(anyhow!(
            "failed to create OCR temporary directory {}: {error}",
            work.display()
        ));
    }
    let result = (|| -> Result<(Vec<u8>, usize)> {
        match engine {
            SelectedOcrEngine::Ocrmypdf => {
                let program = which("ocrmypdf")
                    .ok_or_else(|| anyhow!("ocrmypdf is no longer available on PATH"))?;
                let temp_out = work.join("ocr.pdf");
                let mut command = Command::new(program);
                command.args(ocrmypdf_args(&args.lang, &args.input, &temp_out));
                let output = run_command(&mut command, "ocrmypdf")?;
                if !output.status.success() {
                    bail!("ocrmypdf failed: {}", command_failure(&output));
                }
                let produced = load_document(&temp_out)
                    .with_context(|| "ocrmypdf did not produce a readable PDF")?;
                let count = produced.get_pages().len();
                if count == 0 {
                    bail!("ocrmypdf produced a PDF with no pages");
                }
                let bytes = fs::read(&temp_out)
                    .with_context(|| format!("failed to read {}", temp_out.display()))?;
                Ok((bytes, count))
            }
            SelectedOcrEngine::Tesseract => {
                let pdftoppm = which("pdftoppm")
                    .ok_or_else(|| anyhow!("pdftoppm is no longer available on PATH"))?;
                let tesseract = which("tesseract")
                    .ok_or_else(|| anyhow!("tesseract is no longer available on PATH"))?;
                let prefix = work.join("page");
                let mut command = Command::new(pdftoppm);
                command.args(pdftoppm_ocr_args(OCR_DPI, &args.input, &prefix));
                let output = run_command(&mut command, "pdftoppm")?;
                if !output.status.success() {
                    bail!("pdftoppm failed: {}", command_failure(&output));
                }
                let images = collect_rendered_pages(&work, "png")?;
                if images.is_empty() {
                    bail!(
                        "pdftoppm produced no page images for {}",
                        args.input.display()
                    );
                }
                let mut per_page = Vec::with_capacity(images.len());
                for (number, image) in &images {
                    let out_prefix = work.join(format!("ocr-{number:04}"));
                    let mut command = Command::new(&tesseract);
                    command.args(tesseract_pdf_args(&args.lang, image, &out_prefix));
                    let output = run_command(&mut command, "tesseract")?;
                    if !output.status.success() {
                        bail!(
                            "tesseract failed on page {number}: {}",
                            command_failure(&output)
                        );
                    }
                    let pdf = out_prefix.with_extension("pdf");
                    if !pdf.is_file() {
                        bail!(
                            "tesseract did not produce a PDF for page {number} (is the \
language data '{0}' installed? try `tesseract --list-langs`)",
                            args.lang
                        );
                    }
                    per_page.push(pdf);
                }
                let mut merged = merge_ocr_pdfs(&per_page)?;
                let count = merged.get_pages().len();
                if count != images.len() {
                    bail!("OCR produced {count} page(s), expected {}", images.len());
                }
                let temp_out = work.join("merged.pdf");
                merged
                    .save(&temp_out)
                    .with_context(|| format!("failed to write {}", temp_out.display()))?;
                let bytes = fs::read(&temp_out)
                    .with_context(|| format!("failed to read {}", temp_out.display()))?;
                Ok((bytes, count))
            }
        }
    })();
    let _ = fs::remove_dir_all(&work);
    let (bytes, ocr_pages) = result?;
    ensure_parent(&args.output)?;
    write_atomic(&args.output, &bytes)?;

    if ctx.json {
        json_ok(&json!({
            "operation": "ocr",
            "input": args.input.to_string_lossy(),
            "output": args.output.to_string_lossy(),
            "pages": ocr_pages,
            "language": args.lang,
            "engine": engine.as_str(),
            "status": "written",
            "bytes": bytes.len(),
        }));
    } else {
        ctx.say(&format!(
            "Wrote {} ({ocr_pages} page(s), language {}, engine {}).",
            args.output.display(),
            args.lang,
            engine.as_str()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// pdf sanitize
// ---------------------------------------------------------------------------

#[derive(Args, Debug, Clone)]
pub struct PdfSanitizeArgs {
    /// Input PDF file
    #[arg(value_name = "PDF")]
    pub input: PathBuf,

    /// Output PDF file
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Remove document metadata (Info dictionary and XMP metadata streams)
    #[arg(long)]
    pub remove_metadata: bool,

    /// Remove JavaScript actions and name trees
    #[arg(long)]
    pub remove_js: bool,

    /// Remove embedded files and file attachments
    #[arg(long)]
    pub remove_attachments: bool,

    /// Actually write the sanitized PDF (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite the output if it exists
    #[arg(long)]
    pub overwrite: bool,
}

pub struct PdfSanitizeTool {
    pub args: PdfSanitizeArgs,
}

impl Tool for PdfSanitizeTool {
    fn name(&self) -> &'static str {
        "pdf sanitize"
    }

    fn description(&self) -> &'static str {
        "Remove metadata, JavaScript and attachments from a PDF"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        sanitize(&self.args, ctx)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SanitizeReport {
    metadata_removed: usize,
    javascript_removed: usize,
    attachments_removed: usize,
    objects_pruned: usize,
}

fn sanitize_scope(args: &PdfSanitizeArgs) -> (bool, bool, bool) {
    if !(args.remove_metadata || args.remove_js || args.remove_attachments) {
        (true, true, true)
    } else {
        (
            args.remove_metadata,
            args.remove_js,
            args.remove_attachments,
        )
    }
}

fn catalog_id(document: &Document) -> Result<ObjectId> {
    let root = document
        .trailer
        .get(b"Root")
        .map_err(|_| anyhow!("invalid PDF: trailer /Root is missing"))?;
    root.as_reference()
        .map_err(|_| anyhow!("invalid PDF: trailer /Root is not an indirect reference"))
}

fn resolves_to_metadata(object: &Object, document: &Document) -> bool {
    match resolve_object(object, document) {
        Some(Object::Stream(stream)) => stream.dict.type_is(b"Metadata"),
        Some(Object::Dictionary(dict)) => dict.type_is(b"Metadata"),
        _ => false,
    }
}

fn strip_metadata_refs(object: &mut Object, document: &Document) -> usize {
    match object {
        Object::Dictionary(dict) => strip_metadata_in_dict(dict, document),
        Object::Array(items) => items
            .iter_mut()
            .map(|item| strip_metadata_refs(item, document))
            .sum(),
        Object::Stream(stream) => strip_metadata_in_dict(&mut stream.dict, document),
        _ => 0,
    }
}

fn strip_metadata_in_dict(dict: &mut Dictionary, document: &Document) -> usize {
    let keys: Vec<Vec<u8>> = dict.iter().map(|(key, _)| key.clone()).collect();
    let mut removed = 0;
    for key in keys {
        if key.as_slice() == b"Metadata" {
            let is_metadata = dict
                .get(&key)
                .map(|value| resolves_to_metadata(value, document))
                .unwrap_or(false);
            if is_metadata {
                dict.remove(&key);
                removed += 1;
                continue;
            }
        }
        if let Ok(value) = dict.get_mut(&key) {
            removed += strip_metadata_refs(value, document);
        }
    }
    removed
}

fn remove_metadata_items(document: &mut Document) -> usize {
    let mut removed = 0;
    if document.trailer.remove(b"Info").is_some() {
        removed += 1;
    }
    let ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    let mut updates = Vec::new();
    for id in ids {
        let Some(object) = document.objects.get(&id) else {
            continue;
        };
        let mut object = object.clone();
        let count = strip_metadata_refs(&mut object, document);
        if count > 0 {
            removed += count;
            updates.push((id, object));
        }
    }
    for (id, object) in updates {
        document.objects.insert(id, object);
    }
    removed
}

fn is_name_tree(object: &Object, document: &Document) -> bool {
    let Some(Object::Dictionary(dict)) = resolve_object(object, document) else {
        return false;
    };
    let has_names = dict
        .get(b"Names")
        .map(|value| matches!(resolve_object(value, document), Some(Object::Array(_))))
        .unwrap_or(false);
    let has_kids = dict
        .get(b"Kids")
        .map(|value| matches!(resolve_object(value, document), Some(Object::Array(_))))
        .unwrap_or(false);
    has_names || has_kids
}

fn is_empty_dict(object: &Object, document: &Document) -> bool {
    matches!(resolve_object(object, document), Some(Object::Dictionary(dict)) if dict.is_empty())
}

fn is_javascript_action(object: &Object, document: &Document) -> bool {
    let Some(Object::Dictionary(dict)) = resolve_object(object, document) else {
        return false;
    };
    dict.get(b"S")
        .map(|subtype| name_is(subtype, b"JavaScript"))
        .unwrap_or(false)
}

fn strip_javascript(object: Object, document: &Document) -> (Object, usize) {
    match object {
        Object::Dictionary(mut dict) => {
            let mut removed = 0;
            let keys: Vec<Vec<u8>> = dict.iter().map(|(key, _)| key.clone()).collect();
            for key in keys {
                let value = match dict.get(&key) {
                    Ok(value) => value.clone(),
                    Err(_) => continue,
                };
                if key.as_slice() == b"JavaScript" && is_name_tree(&value, document) {
                    dict.remove(&key);
                    removed += 1;
                    continue;
                }
                if is_javascript_action(&value, document) {
                    dict.remove(&key);
                    removed += 1;
                    continue;
                }
                let (cleaned, count) = strip_javascript(value, document);
                if count > 0 {
                    removed += count;
                    if key.as_slice() == b"AA"
                        && matches!(&cleaned, Object::Dictionary(inner) if inner.is_empty())
                    {
                        dict.remove(&key);
                    } else {
                        dict.set(key, cleaned);
                    }
                }
            }
            (Object::Dictionary(dict), removed)
        }
        Object::Array(items) => {
            let mut removed = 0;
            let mut kept = Vec::with_capacity(items.len());
            for item in items {
                if is_javascript_action(&item, document) {
                    removed += 1;
                    continue;
                }
                let (cleaned, count) = strip_javascript(item, document);
                removed += count;
                kept.push(cleaned);
            }
            (Object::Array(kept), removed)
        }
        Object::Stream(mut stream) => {
            let (cleaned, count) =
                strip_javascript(Object::Dictionary(stream.dict.clone()), document);
            if let Object::Dictionary(dict) = cleaned {
                stream.dict = dict;
            }
            (Object::Stream(stream), count)
        }
        other => (other, 0),
    }
}

fn remove_empty_aa_refs(document: &mut Document) {
    let ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    for id in ids {
        let keys: Vec<Vec<u8>> = match document.objects.get(&id) {
            Some(Object::Dictionary(dict)) => dict
                .iter()
                .filter_map(|(key, value)| {
                    if key.as_slice() == b"AA" && is_empty_dict(value, document) {
                        Some(key.clone())
                    } else {
                        None
                    }
                })
                .collect(),
            _ => continue,
        };
        if keys.is_empty() {
            continue;
        }
        if let Some(Object::Dictionary(dict)) = document.objects.get_mut(&id) {
            for key in keys {
                dict.remove(&key);
            }
        }
    }
}

fn remove_javascript(document: &mut Document) -> usize {
    let mut removed = 0;
    let ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    let mut updates = Vec::new();
    for id in ids {
        let Some(object) = document.objects.get(&id).cloned() else {
            continue;
        };
        let (cleaned, count) = strip_javascript(object, document);
        if count > 0 {
            removed += count;
            updates.push((id, cleaned));
        }
    }
    for (id, object) in updates {
        document.objects.insert(id, object);
    }
    remove_empty_aa_refs(document);
    removed
}

fn is_file_attachment_dict(dict: &Dictionary) -> bool {
    dict.get(b"Subtype")
        .map(|subtype| name_is(subtype, b"FileAttachment"))
        .unwrap_or(false)
}

fn strip_attachments(
    object: Object,
    document: &Document,
    file_annotations: &HashSet<ObjectId>,
) -> (Object, usize) {
    match object {
        Object::Dictionary(mut dict) => {
            let mut removed = 0;
            let keys: Vec<Vec<u8>> = dict.iter().map(|(key, _)| key.clone()).collect();
            for key in keys {
                let value = match dict.get(&key) {
                    Ok(value) => value.clone(),
                    Err(_) => continue,
                };
                if key.as_slice() == b"AF" {
                    dict.remove(&key);
                    removed += 1;
                    continue;
                }
                if key.as_slice() == b"EmbeddedFiles" && is_name_tree(&value, document) {
                    dict.remove(&key);
                    removed += 1;
                    continue;
                }
                let (cleaned, count) = strip_attachments(value, document, file_annotations);
                if count > 0 {
                    removed += count;
                    dict.set(key, cleaned);
                }
            }
            (Object::Dictionary(dict), removed)
        }
        Object::Array(items) => {
            let mut removed = 0;
            let mut kept = Vec::with_capacity(items.len());
            for item in items {
                let is_attachment = match &item {
                    Object::Reference(id) => file_annotations.contains(id),
                    Object::Dictionary(dict) => is_file_attachment_dict(dict),
                    _ => false,
                };
                if is_attachment {
                    removed += 1;
                    continue;
                }
                let (cleaned, count) = strip_attachments(item, document, file_annotations);
                removed += count;
                kept.push(cleaned);
            }
            (Object::Array(kept), removed)
        }
        Object::Stream(mut stream) => {
            let (cleaned, count) = strip_attachments(
                Object::Dictionary(stream.dict.clone()),
                document,
                file_annotations,
            );
            if let Object::Dictionary(dict) = cleaned {
                stream.dict = dict;
            }
            (Object::Stream(stream), count)
        }
        other => (other, 0),
    }
}

fn remove_attachments_items(document: &mut Document) -> usize {
    let file_annotations: HashSet<ObjectId> = document
        .objects
        .iter()
        .filter_map(|(id, object)| match object {
            Object::Dictionary(dict) if is_file_attachment_dict(dict) => Some(*id),
            _ => None,
        })
        .collect();
    let mut removed = 0;
    let ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    let mut updates = Vec::new();
    for id in ids {
        let Some(object) = document.objects.get(&id).cloned() else {
            continue;
        };
        let (cleaned, count) = strip_attachments(object, document, &file_annotations);
        if count > 0 {
            removed += count;
            updates.push((id, cleaned));
        }
    }
    for (id, object) in updates {
        document.objects.insert(id, object);
    }
    removed
}

fn cleanup_empty_catalog_names(document: &mut Document) -> Result<()> {
    let catalog_id = catalog_id(document)?;
    let names = document
        .get_dictionary(catalog_id)?
        .get(b"Names")
        .ok()
        .cloned();
    let Some(names) = names else {
        return Ok(());
    };
    if is_empty_dict(&names, document) {
        document.get_dictionary_mut(catalog_id)?.remove(b"Names");
    }
    Ok(())
}

fn collect_references(object: &Object, references: &mut Vec<ObjectId>) {
    match object {
        Object::Reference(id) => references.push(*id),
        Object::Array(items) => {
            for item in items {
                collect_references(item, references);
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                collect_references(value, references);
            }
        }
        Object::Stream(stream) => {
            for (_, value) in stream.dict.iter() {
                collect_references(value, references);
            }
        }
        _ => {}
    }
}

fn prune_unreachable(document: &mut Document) -> usize {
    if document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .is_err()
    {
        return 0;
    }
    let mut reachable: HashSet<ObjectId> = HashSet::new();
    let mut stack = Vec::new();
    for (key, value) in document.trailer.iter() {
        if key.as_slice() == b"Prev" || key.as_slice() == b"XRefStm" {
            continue;
        }
        collect_references(value, &mut stack);
    }
    while let Some(id) = stack.pop() {
        if !reachable.insert(id) {
            continue;
        }
        let Some(object) = document.objects.get(&id) else {
            continue;
        };
        collect_references(object, &mut stack);
    }
    let before = document.objects.len();
    document.objects.retain(|id, _| reachable.contains(id));
    before - document.objects.len()
}

fn apply_sanitize(
    document: &mut Document,
    remove_metadata: bool,
    remove_javascript_flag: bool,
    remove_attachments_flag: bool,
) -> Result<SanitizeReport> {
    let mut report = SanitizeReport::default();
    if remove_metadata {
        report.metadata_removed = remove_metadata_items(document);
    }
    if remove_javascript_flag {
        report.javascript_removed = remove_javascript(document);
    }
    if remove_attachments_flag {
        report.attachments_removed = remove_attachments_items(document);
    }
    cleanup_empty_catalog_names(document)?;
    report.objects_pruned = prune_unreachable(document);
    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RemainingCategories {
    metadata: bool,
    javascript: bool,
    attachments: bool,
}

fn metadata_in_dict(dict: &Dictionary, document: &Document) -> bool {
    if dict.type_is(b"Metadata") {
        return true;
    }
    for (key, value) in dict.iter() {
        if key.as_slice() == b"Metadata" && resolves_to_metadata(value, document) {
            return true;
        }
        if scan_metadata(value, document) {
            return true;
        }
    }
    false
}

fn scan_metadata(object: &Object, document: &Document) -> bool {
    match object {
        Object::Dictionary(dict) => metadata_in_dict(dict, document),
        Object::Array(items) => items.iter().any(|item| scan_metadata(item, document)),
        Object::Stream(stream) => {
            stream.dict.type_is(b"Metadata") || metadata_in_dict(&stream.dict, document)
        }
        _ => false,
    }
}

fn has_metadata(document: &Document) -> bool {
    if document.trailer.get(b"Info").is_ok() {
        return true;
    }
    document
        .objects
        .values()
        .any(|object| scan_metadata(object, document))
}

fn scan_javascript(object: &Object, document: &Document) -> bool {
    match object {
        Object::Dictionary(dict) => {
            if dict
                .get(b"S")
                .map(|value| name_is(value, b"JavaScript"))
                .unwrap_or(false)
            {
                return true;
            }
            for (key, value) in dict.iter() {
                if key.as_slice() == b"JavaScript" && is_name_tree(value, document) {
                    return true;
                }
                if is_javascript_action(value, document) {
                    return true;
                }
                if scan_javascript(value, document) {
                    return true;
                }
            }
            false
        }
        Object::Array(items) => items
            .iter()
            .any(|item| is_javascript_action(item, document) || scan_javascript(item, document)),
        _ => false,
    }
}

fn has_javascript(document: &Document) -> bool {
    document
        .objects
        .values()
        .any(|object| scan_javascript(object, document))
}

fn attachment_in_dict(dict: &Dictionary, document: &Document) -> bool {
    if dict.type_is(b"EmbeddedFile") || is_file_attachment_dict(dict) {
        return true;
    }
    for (key, value) in dict.iter() {
        match key.as_slice() {
            b"AF" => return true,
            b"EmbeddedFiles" if is_name_tree(value, document) => return true,
            b"Type" if name_is(value, b"Filespec") || name_is(value, b"EmbeddedFile") => {
                return true
            }
            _ => {}
        }
        if scan_attachments(value, document) {
            return true;
        }
    }
    false
}

fn scan_attachments(object: &Object, document: &Document) -> bool {
    match object {
        Object::Dictionary(dict) => attachment_in_dict(dict, document),
        Object::Array(items) => items.iter().any(|item| scan_attachments(item, document)),
        Object::Stream(stream) => {
            stream.dict.type_is(b"EmbeddedFile") || attachment_in_dict(&stream.dict, document)
        }
        _ => false,
    }
}

fn has_attachments(document: &Document) -> bool {
    document
        .objects
        .values()
        .any(|object| scan_attachments(object, document))
}

fn remaining_categories(document: &Document) -> RemainingCategories {
    RemainingCategories {
        metadata: has_metadata(document),
        javascript: has_javascript(document),
        attachments: has_attachments(document),
    }
}

fn sanitize(args: &PdfSanitizeArgs, ctx: &Context) -> Result<()> {
    if !args.input.is_file() {
        bail!("{} does not exist or is not a file", args.input.display());
    }
    if args.output.is_dir() {
        bail!("--output '{}' is a directory", args.output.display());
    }
    check_output(&args.output, args.overwrite)?;
    let document = load_document(&args.input)?;
    if document.is_encrypted() {
        bail!(
            "{} is encrypted; decrypt it before sanitizing",
            args.input.display()
        );
    }
    let pages = document.get_pages().len();
    if pages == 0 {
        bail!("{} contains no pages", args.input.display());
    }
    catalog_id(&document)?;
    let (remove_metadata, remove_javascript_flag, remove_attachments_flag) = sanitize_scope(args);
    let applied = args.apply && !ctx.dry_run;
    let mut working = document;
    let report = apply_sanitize(
        &mut working,
        remove_metadata,
        remove_javascript_flag,
        remove_attachments_flag,
    )?;
    let remaining = remaining_categories(&working);
    if applied {
        save_document_atomic(&mut working, &args.output)?;
    }
    let bytes = if applied {
        fs::metadata(&args.output).map(|meta| meta.len()).ok()
    } else {
        None
    };
    let status = if applied { "written" } else { "planned" };

    if ctx.json {
        let mut value = json!({
            "operation": "sanitize",
            "input": args.input.to_string_lossy(),
            "output": args.output.to_string_lossy(),
            "pages": pages,
            "selected": {
                "metadata": remove_metadata,
                "javascript": remove_javascript_flag,
                "attachments": remove_attachments_flag,
            },
            "removed": {
                "metadata": report.metadata_removed,
                "javascript": report.javascript_removed,
                "attachments": report.attachments_removed,
                "objects": report.objects_pruned,
            },
            "remaining": {
                "metadata": remaining.metadata,
                "javascript": remaining.javascript,
                "attachments": remaining.attachments,
            },
            "status": status,
        });
        if let Some(bytes) = bytes {
            value["bytes"] = json!(bytes);
        }
        json_ok(&value);
    } else if applied {
        ctx.say(&format!(
            "Sanitized {} -> {} ({pages} page(s); removed {} metadata item(s), \
{} JavaScript item(s), {} attachment item(s), {} unreachable object(s); {}).",
            args.input.display(),
            args.output.display(),
            report.metadata_removed,
            report.javascript_removed,
            report.attachments_removed,
            report.objects_pruned,
            human_bytes(bytes.unwrap_or(0))
        ));
    } else {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        ctx.say(&format!(
            "[planned] sanitize {} -> {} ({pages} page(s))",
            args.input.display(),
            args.output.display()
        ));
        ctx.say(&format!(
            "Would remove {} metadata item(s), {} JavaScript item(s), {} attachment item(s), \
{} unreachable object(s).",
            report.metadata_removed,
            report.javascript_removed,
            report.attachments_removed,
            report.objects_pruned
        ));
        ctx.say("Preview only: no file was written. Use --apply to sanitize.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use lopdf::{dictionary, Document, Object, Stream};
    use serde_json::{json, Value as JsonValue};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn write_test_image(path: &Path, width: u32, height: u32, pixel: [u8; 3]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        image::RgbImage::from_pixel(width, height, image::Rgb(pixel))
            .save(path)
            .unwrap();
    }

    fn text_pdf(path: &Path, pages: usize, label: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut page_ids = Vec::new();
        for page in 1..=pages {
            let content = format!(
                "BT /F1 24 Tf 72 720 Td ({label} page {page} with enough extractable text) Tj ET\n"
            );
            let content_id = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => content_id,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            page_ids.push(page_id);
        }
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => pages as u32,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        document.save(path).unwrap();
    }

    fn rich_pdf(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut document = Document::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let embedded_id = document.add_object(Stream::new(
            dictionary! { "Type" => "EmbeddedFile", "Subtype" => "text/plain" },
            b"secret attachment contents".to_vec(),
        ));
        let filespec_id = document.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("secret.txt"),
            "EF" => dictionary! { "F" => embedded_id },
        });
        let tree_action_id = document.add_object(dictionary! {
            "Type" => "Action",
            "S" => "JavaScript",
            "JS" => Object::string_literal("app.alert('tree')"),
        });
        let names_id = document.add_object(dictionary! {
            "JavaScript" => dictionary! {
                "Names" => vec![
                    Object::string_literal("init"),
                    Object::Reference(tree_action_id),
                ],
            },
            "EmbeddedFiles" => dictionary! {
                "Names" => vec![
                    Object::string_literal("secret.txt"),
                    Object::Reference(filespec_id),
                ],
            },
        });
        let metadata_id = document.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>".to_vec(),
        ));
        let mut page_ids = Vec::new();
        for page in 1..=2u32 {
            let content = format!(
                "BT /F1 18 Tf 72 720 Td (Sanitize page {page} with enough extractable text) Tj ET\n"
            );
            let content_id = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let link_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Link",
                "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()],
                "A" => dictionary! {
                    "Type" => "Action",
                    "S" => "URI",
                    "URI" => Object::string_literal("https://example.com"),
                },
            });
            let attachment_id = document.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FileAttachment",
                "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()],
                "FS" => Object::Reference(filespec_id),
            });
            let page_action_id = document.add_object(dictionary! {
                "Type" => "Action",
                "S" => "JavaScript",
                "JS" => Object::string_literal("app.alert('page')"),
            });
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => content_id,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Annots" => vec![Object::Reference(link_id), Object::Reference(attachment_id)],
                "OpenAction" => Object::Reference(page_action_id),
                "AA" => dictionary! { "O" => Object::Reference(page_action_id) },
            });
            page_ids.push(page_id);
        }
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => page_ids.len() as u32,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Metadata" => metadata_id,
            "OpenAction" => dictionary! {
                "Type" => "Action",
                "S" => "JavaScript",
                "JS" => Object::string_literal("app.alert('open')"),
            },
            "Names" => names_id,
            "AF" => vec![Object::Reference(filespec_id)],
        });
        let info_id = document.add_object(dictionary! {
            "Title" => Object::string_literal("Sanitize test"),
            "Author" => Object::string_literal("Tester"),
        });
        document.trailer.set("Root", catalog_id);
        document.trailer.set("Info", info_id);
        document.save(path).unwrap();
    }

    fn extract_args(input: &Path, output: Option<&Path>) -> PdfExtractArgs {
        PdfExtractArgs {
            input: input.to_path_buf(),
            output: output.map(Path::to_path_buf),
            pages: None,
            text: false,
            images: false,
            metadata: false,
            tables: false,
            assets: false,
            apply: false,
            overwrite: false,
        }
    }

    fn to_img_args(input: &Path, output: &Path) -> PdfToImgArgs {
        PdfToImgArgs {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            dpi: 150,
            format: ToImgFormat::Png,
            pages: None,
            apply: false,
            overwrite: false,
        }
    }

    fn img_to_pdf_args(images: Vec<PathBuf>, output: &Path) -> ImgToPdfArgs {
        ImgToPdfArgs {
            images,
            output: output.to_path_buf(),
            page_size: PageSize::Auto,
            apply: false,
            overwrite: false,
        }
    }

    fn ocr_args(input: &Path, output: &Path) -> PdfOcrArgs {
        PdfOcrArgs {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            lang: "eng".to_string(),
            engine: OcrEngine::Auto,
            apply: false,
            overwrite: false,
        }
    }

    fn sanitize_args(input: &Path, output: &Path) -> PdfSanitizeArgs {
        PdfSanitizeArgs {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            remove_metadata: false,
            remove_js: false,
            remove_attachments: false,
            apply: false,
            overwrite: false,
        }
    }

    fn osvec(args: Vec<OsString>) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn extraction_modes_default_to_text_and_honor_flags() {
        let base = extract_args(Path::new("book.pdf"), None);
        assert!(base.wants_text());
        assert!(!base.wants_images());

        let mut images = base.clone();
        images.images = true;
        assert!(!images.wants_text());
        assert!(images.wants_images());

        let mut assets = base.clone();
        assets.assets = true;
        assert!(!assets.wants_text());
        assert!(assets.wants_images());

        let mut metadata = base.clone();
        metadata.metadata = true;
        assert!(!metadata.wants_text());

        let mut tables = base.clone();
        tables.tables = true;
        assert!(!tables.wants_text());

        let mut text = base.clone();
        text.text = true;
        assert!(text.wants_text());

        let mut combined = base;
        combined.text = true;
        combined.images = true;
        combined.metadata = true;
        assert!(combined.wants_text());
        assert!(combined.wants_images());
    }

    #[test]
    fn extract_defaults_to_text_and_writes_text_and_metadata() {
        let dir = tmpdir("pdf-extra-extract-text");
        let input = dir.join("book.pdf");
        text_pdf(&input, 2, "Book");
        let out = dir.join("out");
        let mut args = extract_args(&input, Some(&out));
        args.pages = Some("1".into());
        args.apply = true;
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
        let text = fs::read_to_string(out.join("book.txt")).unwrap();
        assert!(text.contains("Book page 1 with enough extractable text"));
        assert!(!text.contains("Book page 2"));
        let metadata: JsonValue =
            serde_json::from_slice(&fs::read(out.join("book.json")).unwrap()).unwrap();
        assert_eq!(metadata["format"], "pdf");
        assert_eq!(metadata["pages"], 2);
        assert_eq!(metadata["selected_pages"], json!([1]));
        assert!(metadata["source"].as_str().unwrap().ends_with("book.pdf"));

        let meta_dir = dir.join("meta");
        let mut args = extract_args(&input, Some(&meta_dir));
        args.metadata = true;
        args.apply = true;
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
        assert!(meta_dir.join("book.json").is_file());
        assert!(!meta_dir.join("book.txt").exists());
        let metadata: JsonValue =
            serde_json::from_slice(&fs::read(meta_dir.join("book.json")).unwrap()).unwrap();
        assert_eq!(metadata["pages"], 2);
        assert_eq!(metadata["selected_pages"], json!([1, 2]));

        let preview_dir = dir.join("preview");
        let args = extract_args(&input, Some(&preview_dir));
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
        assert!(!preview_dir.exists());
    }

    #[test]
    fn extract_images_writes_decodable_assets_and_metadata() {
        let dir = tmpdir("pdf-extra-extract-images");
        let first = dir.join("first.png");
        let second = dir.join("second.jpeg");
        write_test_image(&first, 32, 16, [255, 0, 0]);
        write_test_image(&second, 16, 32, [0, 0, 255]);
        let mut built = build_image_pdf(&[first, second], PageSize::Auto).unwrap();
        let input = dir.join("photos.pdf");
        built.save(&input).unwrap();

        let out = dir.join("out");
        let mut args = extract_args(&input, Some(&out));
        args.images = true;
        args.metadata = true;
        args.apply = true;
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
        let entries: Vec<PathBuf> = fs::read_dir(&out)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let images: Vec<&PathBuf> = entries
            .iter()
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jpg"))
            .collect();
        assert_eq!(images.len(), 2);
        for image_path in images {
            let decoded = image::open(image_path).unwrap();
            assert!(decoded.width() > 0 && decoded.height() > 0);
        }
        assert!(out.join("photos.json").is_file());
    }

    #[test]
    fn extract_tables_is_explicitly_unsupported() {
        assert_eq!(extraction_warnings(true), vec![TABLES_WARNING.to_string()]);
        assert!(extraction_warnings(false).is_empty());

        let dir = tmpdir("pdf-extra-extract-tables");
        let input = dir.join("book.pdf");
        text_pdf(&input, 1, "Table");
        let out = dir.join("tables");
        let mut args = extract_args(&input, Some(&out));
        args.tables = true;
        args.apply = true;
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
        assert!(!out.exists());

        let mut args = extract_args(&input, None);
        args.tables = true;
        PdfExtractTool { args }.run(&test_ctx()).unwrap();
    }

    #[test]
    fn to_img_naming_and_page_plan() {
        assert_eq!(page_plan(None, 5).unwrap(), vec![1, 2, 3, 4, 5]);
        assert_eq!(page_plan(Some("1-2,4"), 5).unwrap(), vec![1, 2, 4]);
        assert!(page_plan(Some("9"), 5).is_err());
        assert!(page_plan(None, 0).is_err());
        assert_eq!(zero_pad_width(9), 1);
        assert_eq!(zero_pad_width(10), 2);
        assert_eq!(zero_pad_width(100), 3);
        assert_eq!(page_file_name("book", 2, 1, "png"), "book-2.png");
        assert_eq!(page_file_name("book", 2, 2, "jpg"), "book-02.jpg");
        assert_eq!(contiguous_runs(&[1, 2, 4, 5]), vec![(1, 2), (4, 5)]);
        assert!(contiguous_runs(&[]).is_empty());
        assert_eq!(ToImgFormat::Png.extension(), "png");
        assert_eq!(ToImgFormat::Jpeg.extension(), "jpg");
        assert_eq!(ToImgFormat::Webp.extension(), "webp");
        assert_eq!(ToImgFormat::Png.render_extension(), "png");
        assert_eq!(ToImgFormat::Jpeg.render_extension(), "jpg");
        assert_eq!(ToImgFormat::Webp.render_extension(), "png");

        let input = Path::new("/tmp/book.pdf");
        let prefix = Path::new("/tmp/work/page");
        assert_eq!(
            osvec(pdftoppm_args(100, ToImgFormat::Png, 2, 3, input, prefix)),
            [
                "-r",
                "100",
                "-png",
                "-f",
                "2",
                "-l",
                "3",
                "/tmp/book.pdf",
                "/tmp/work/page"
            ]
        );
        assert!(pdftoppm_args(72, ToImgFormat::Jpeg, 1, 1, input, prefix)
            .iter()
            .any(|arg| arg == "-jpeg"));
        assert!(pdftoppm_args(72, ToImgFormat::Webp, 1, 1, input, prefix)
            .iter()
            .any(|arg| arg == "-png"));
        assert_eq!(
            osvec(mutool_args(150, 2, 3, input, prefix)),
            [
                "draw",
                "-r",
                "150",
                "-o",
                "/tmp/work/page-%d.png",
                "/tmp/book.pdf",
                "2-3"
            ]
        );
        assert_eq!(
            osvec(mutool_args(150, 1, 1, input, prefix)).last().unwrap(),
            "1"
        );
        assert_eq!(
            osvec(mutool_args(150, 2, 4, input, prefix)).last().unwrap(),
            "2-4"
        );
    }

    #[cfg(unix)]
    #[test]
    fn render_pages_uses_renderer_command_with_page_range() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tmpdir("pdf-extra-render-fake");
        let script = dir.join("fake-pdftoppm");
        fs::write(
            &script,
            r#"#!/bin/sh
ext=png
start=1
end=1
while [ $# -gt 0 ]; do
    case "$1" in
        -r) shift 2 ;;
        -png) ext=png; shift ;;
        -jpeg) ext=jpg; shift ;;
        -f) start="$2"; shift 2 ;;
        -l) end="$2"; shift 2 ;;
        *) break ;;
    esac
done
prefix="$2"
mkdir -p "$(dirname "$prefix")"
p=$(printf '%02d' "$start")
cp "$1" "$prefix-$p.$ext"
p=$(printf '%02d' "$end")
cp "$1" "$prefix-$p.$ext"
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).unwrap();

        let input = dir.join("book.pdf");
        fs::write(&input, b"fake renderer input").unwrap();
        let work = dir.join("work");
        fs::create_dir_all(&work).unwrap();
        let renderer = Renderer::Pdftoppm(script);
        let pages = render_pages(&renderer, &input, 100, ToImgFormat::Png, 2, 3, &work).unwrap();
        assert_eq!(
            pages,
            vec![
                (2, work.join("render-2-3-02.png")),
                (3, work.join("render-2-3-03.png")),
            ]
        );
        for (_, path) in &pages {
            assert_eq!(fs::read(path).unwrap(), fs::read(&input).unwrap());
        }
    }

    #[test]
    fn to_img_preview_and_conflicts_are_safe() {
        let dir = tmpdir("pdf-extra-toimg-preview");
        let input = dir.join("book.pdf");
        text_pdf(&input, 2, "Book");
        let out = dir.join("pages");
        let args = to_img_args(&input, &out);
        if detect_renderer().is_some() {
            to_img(&args, &test_ctx()).unwrap();
            assert!(!out.exists());
        } else {
            let error = to_img(&args, &test_ctx()).unwrap_err().to_string();
            assert!(error.contains("no PDF renderer found"));
        }

        let mut args = to_img_args(&input, &out);
        args.dpi = 0;
        let error = to_img(&args, &test_ctx()).unwrap_err().to_string();
        assert!(error.contains("--dpi must be between 1 and 4800"));

        let mut args = to_img_args(&input, &out);
        args.pages = Some("9".into());
        assert!(to_img(&args, &test_ctx()).is_err());

        fs::create_dir_all(&out).unwrap();
        let existing = out.join("book-2.png");
        fs::write(&existing, b"old image").unwrap();
        let mut args = to_img_args(&input, &out);
        args.pages = Some("2".into());
        args.apply = true;
        if detect_renderer().is_some() {
            let error = to_img(&args, &test_ctx()).unwrap_err().to_string();
            assert!(error.contains("already exists"));
            assert_eq!(fs::read(&existing).unwrap(), b"old image");
        }
    }

    #[test]
    fn to_img_renders_pages_when_pdftoppm_is_available() {
        if !matches!(detect_renderer(), Some(Renderer::Pdftoppm(_))) {
            return;
        }
        let dir = tmpdir("pdf-extra-toimg-render");
        let input = dir.join("book.pdf");
        text_pdf(&input, 2, "Book");
        let out = dir.join("pages");
        let mut args = to_img_args(&input, &out);
        args.dpi = 48;
        args.pages = Some("2".into());
        args.apply = true;
        to_img(&args, &test_ctx()).unwrap();
        let target = out.join("book-2.png");
        assert!(target.is_file());
        let rendered = image::open(&target).unwrap();
        assert!(rendered.width() > 0 && rendered.height() > 0);

        let mut args = to_img_args(&input, &out);
        args.pages = Some("1".into());
        args.apply = true;
        to_img(&args, &test_ctx()).unwrap();
        assert!(out.join("book-1.png").is_file());

        let preview = dir.join("preview");
        let mut args = to_img_args(&input, &preview);
        args.pages = Some("1".into());
        to_img(&args, &test_ctx()).unwrap();
        assert!(!preview.exists());
    }

    fn number(object: &Object) -> f32 {
        match object {
            Object::Integer(value) => *value as f32,
            Object::Real(value) => *value,
            other => panic!("expected a number, got {other:?}"),
        }
    }

    fn media_box(document: &Document, page: u32) -> (f32, f32) {
        let page_id = *document.get_pages().get(&page).unwrap();
        let page = document.get_object(page_id).unwrap().as_dict().unwrap();
        let media_box = page.get(b"MediaBox").unwrap().as_array().unwrap();
        assert_eq!(media_box.len(), 4);
        (
            number(&media_box[2]) - number(&media_box[0]),
            number(&media_box[3]) - number(&media_box[1]),
        )
    }

    #[test]
    fn img_to_pdf_builds_valid_pdf_with_expected_page_sizes() {
        let dir = tmpdir("pdf-extra-img2pdf");
        let landscape = dir.join("landscape.png");
        let portrait = dir.join("portrait.jpg");
        write_test_image(&landscape, 64, 32, [200, 10, 10]);
        write_test_image(&portrait, 32, 48, [10, 10, 200]);

        let mut auto =
            build_image_pdf(&[landscape.clone(), portrait.clone()], PageSize::Auto).unwrap();
        let path = dir.join("auto.pdf");
        auto.save(&path).unwrap();
        let loaded = Document::load(&path).unwrap();
        assert_eq!(loaded.get_pages().len(), 2);
        assert_eq!(media_box(&loaded, 1), (48.0, 24.0));
        assert_eq!(media_box(&loaded, 2), (24.0, 36.0));
        for page in 1..=2 {
            let page_id = *loaded.get_pages().get(&page).unwrap();
            let page = loaded.get_object(page_id).unwrap().as_dict().unwrap();
            let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
            let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
            let image_ref = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
            let stream = loaded.get_object(image_ref).unwrap().as_stream().unwrap();
            assert_eq!(
                stream.dict.get(b"Subtype").unwrap().as_name().unwrap(),
                b"Image"
            );
            assert_eq!(
                stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
                b"DCTDecode"
            );
        }

        let mut a4 = build_image_pdf(std::slice::from_ref(&landscape), PageSize::A4).unwrap();
        let a4_path = dir.join("a4.pdf");
        a4.save(&a4_path).unwrap();
        let loaded = Document::load(&a4_path).unwrap();
        assert_eq!(media_box(&loaded, 1), (595.0, 842.0));
        let page_id = *loaded.get_pages().get(&1).unwrap();
        let page = loaded.get_object(page_id).unwrap().as_dict().unwrap();
        let contents_id = page.get(b"Contents").unwrap().as_reference().unwrap();
        let contents = loaded.get_object(contents_id).unwrap().as_stream().unwrap();
        let content = String::from_utf8_lossy(&contents.content);
        assert!(content.contains("/Im0 Do"));

        let mut letter = build_image_pdf(&[portrait], PageSize::Letter).unwrap();
        let letter_path = dir.join("letter.pdf");
        letter.save(&letter_path).unwrap();
        let loaded = Document::load(&letter_path).unwrap();
        assert_eq!(media_box(&loaded, 1), (612.0, 792.0));
    }

    #[test]
    fn img_to_pdf_tool_previews_safely_and_rejects_bad_inputs() {
        let dir = tmpdir("pdf-extra-img2pdf-tool");
        let first = dir.join("first.png");
        write_test_image(&first, 32, 32, [0, 128, 0]);
        let output = dir.join("out.pdf");

        let args = img_to_pdf_args(vec![first.clone()], &output);
        ImgToPdfTool { args }.run(&test_ctx()).unwrap();
        assert!(!output.exists());

        let mut args = img_to_pdf_args(vec![first.clone()], &output);
        args.apply = true;
        ImgToPdfTool { args }.run(&test_ctx()).unwrap();
        let loaded = Document::load(&output).unwrap();
        assert_eq!(loaded.get_pages().len(), 1);
        assert_eq!(media_box(&loaded, 1), (24.0, 24.0));

        let mut args = img_to_pdf_args(vec![first.clone()], &output);
        args.apply = true;
        let error = ImgToPdfTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));

        let mut args = img_to_pdf_args(vec![first.clone()], &output);
        args.apply = true;
        args.overwrite = true;
        ImgToPdfTool { args }.run(&test_ctx()).unwrap();
        assert_eq!(Document::load(&output).unwrap().get_pages().len(), 1);

        let dry_output = dir.join("dry.pdf");
        let mut context = test_ctx();
        context.dry_run = true;
        let mut args = img_to_pdf_args(vec![first.clone()], &dry_output);
        args.apply = true;
        ImgToPdfTool { args }.run(&context).unwrap();
        assert!(!dry_output.exists());

        let mut args = img_to_pdf_args(vec![first.clone()], &first);
        args.apply = true;
        args.overwrite = true;
        let error = ImgToPdfTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("would overwrite input image"));
        assert!(image::open(&first).is_ok());

        let bad = dir.join("bad.png");
        fs::write(&bad, b"this is not an image").unwrap();
        let bad_output = dir.join("bad.pdf");
        let mut args = img_to_pdf_args(vec![bad], &bad_output);
        args.apply = true;
        let error = ImgToPdfTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("bad.png"));
        assert!(!bad_output.exists());
    }

    fn auto_ocr_engine_available() -> bool {
        select_ocr_engine(OcrEngine::Auto, |name| which(name).is_some()).is_ok()
    }

    #[test]
    fn ocr_engine_selection_and_args() {
        let all = |name: &str| matches!(name, "ocrmypdf" | "tesseract" | "pdftoppm");
        assert_eq!(
            select_ocr_engine(OcrEngine::Auto, all).unwrap(),
            SelectedOcrEngine::Ocrmypdf
        );
        assert_eq!(
            select_ocr_engine(OcrEngine::Auto, |name| {
                matches!(name, "tesseract" | "pdftoppm")
            })
            .unwrap(),
            SelectedOcrEngine::Tesseract
        );
        let error = select_ocr_engine(OcrEngine::Auto, |_| false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no OCR engine found"));
        let error = select_ocr_engine(OcrEngine::Tesseract, |name| name == "tesseract")
            .unwrap_err()
            .to_string();
        assert!(error.contains("pdftoppm"));
        let error = select_ocr_engine(OcrEngine::Tesseract, |name| name == "pdftoppm")
            .unwrap_err()
            .to_string();
        assert!(error.contains("tesseract"));
        let error = select_ocr_engine(OcrEngine::Ocrmypdf, |_| false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ocrmypdf was requested"));
        assert_eq!(SelectedOcrEngine::Ocrmypdf.as_str(), "ocrmypdf");
        assert_eq!(SelectedOcrEngine::Tesseract.as_str(), "tesseract");

        let input = Path::new("/tmp/scan.pdf");
        let output = Path::new("/tmp/searchable.pdf");
        assert_eq!(
            osvec(ocrmypdf_args("fra+eng", input, output)),
            [
                "--skip-text",
                "--quiet",
                "--output-type",
                "pdf",
                "--language",
                "fra+eng",
                "/tmp/scan.pdf",
                "/tmp/searchable.pdf"
            ]
        );
        let work = Path::new("/tmp/work");
        let page = work.join("page");
        let page_text = page.to_string_lossy().into_owned();
        assert_eq!(
            osvec(pdftoppm_ocr_args(300, input, &page)),
            ["-r", "300", "-png", "/tmp/scan.pdf", page_text.as_str()]
        );
        let image = work.join("page-1.png");
        let image_text = image.to_string_lossy().into_owned();
        let prefix = work.join("ocr-1");
        let prefix_text = prefix.to_string_lossy().into_owned();
        assert_eq!(
            osvec(tesseract_pdf_args("eng", &image, &prefix)),
            [
                image_text.as_str(),
                prefix_text.as_str(),
                "-l",
                "eng",
                "pdf"
            ]
        );
    }

    #[test]
    fn ocr_merges_rendered_pages_in_numeric_order() {
        let dir = tmpdir("pdf-extra-ocr-pages");
        let work = dir.join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("page-10.png"), b"ten").unwrap();
        fs::write(work.join("page-2.png"), b"two").unwrap();
        fs::write(work.join("page-02.png"), b"two padded").unwrap();
        fs::write(work.join("page-01.png"), b"one").unwrap();
        fs::write(work.join("notes.txt"), b"ignore").unwrap();
        let pages = collect_rendered_pages(&work, "png").unwrap();
        let numbers: Vec<(u32, String)> = pages
            .iter()
            .map(|(number, path)| {
                (
                    *number,
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            numbers,
            vec![
                (1, "page-01.png".to_string()),
                (2, "page-02.png".to_string()),
                (10, "page-10.png".to_string())
            ]
        );

        let first = dir.join("one.pdf");
        let second = dir.join("two.pdf");
        text_pdf(&first, 2, "OCR one");
        text_pdf(&second, 1, "OCR two");
        let mut document = merge_ocr_pdfs(&[first, second]).unwrap();
        let merged = dir.join("merged.pdf");
        document.save(&merged).unwrap();
        let loaded = Document::load(&merged).unwrap();
        assert_eq!(loaded.get_pages().len(), 3);
        let text = loaded.extract_text(&[1, 2, 3]).unwrap();
        assert!(text.contains("OCR one page 1"));
        assert!(text.contains("OCR one page 2"));
        assert!(text.contains("OCR two page 1"));
    }

    #[test]
    fn ocr_preview_and_engine_errors_are_safe() {
        let dir = tmpdir("pdf-extra-ocr-preview");
        let input = dir.join("scan.pdf");
        text_pdf(&input, 1, "Scan");
        let out = dir.join("searchable.pdf");

        let mut args = ocr_args(&input, &input);
        args.apply = true;
        let error = PdfOcrTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("--output must differ from the input PDF"));

        fs::write(&out, b"old output").unwrap();
        let args = ocr_args(&input, &out);
        let error = PdfOcrTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(&out).unwrap(), b"old output");
        fs::remove_file(&out).unwrap();

        if auto_ocr_engine_available() {
            let args = ocr_args(&input, &out);
            PdfOcrTool { args }.run(&test_ctx()).unwrap();
            assert!(!out.exists());
            if which("tesseract").is_some() && which("pdftoppm").is_some() {
                let mut args = ocr_args(&input, &out);
                args.engine = OcrEngine::Tesseract;
                PdfOcrTool { args }.run(&test_ctx()).unwrap();
                assert!(!out.exists());
            }
        } else {
            let args = ocr_args(&input, &out);
            let error = PdfOcrTool { args }
                .run(&test_ctx())
                .unwrap_err()
                .to_string();
            assert!(error.contains("no OCR engine found"));
            assert!(!out.exists());
        }

        if which("ocrmypdf").is_none() {
            let mut args = ocr_args(&input, &out);
            args.engine = OcrEngine::Ocrmypdf;
            args.apply = true;
            let error = PdfOcrTool { args }
                .run(&test_ctx())
                .unwrap_err()
                .to_string();
            assert!(error.contains("ocrmypdf was requested"));
            assert!(!out.exists());
        }
    }

    fn object_name_eq(object: Option<&Object>, expected: &[u8]) -> bool {
        object.and_then(|value| value.as_name().ok()) == Some(expected)
    }

    #[test]
    fn sanitize_removes_metadata_javascript_and_attachments() {
        let dir = tmpdir("pdf-extra-sanitize");
        let input = dir.join("dirty.pdf");
        rich_pdf(&input);
        let out = dir.join("clean.pdf");
        let mut args = sanitize_args(&input, &out);
        args.apply = true;
        PdfSanitizeTool { args }.run(&test_ctx()).unwrap();

        let loaded = Document::load(&out).unwrap();
        assert_eq!(loaded.get_pages().len(), 2);
        assert!(loaded.trailer.get(b"Info").is_err());

        let mut metadata_objects = 0;
        let mut embedded_objects = 0;
        let mut javascript_actions = 0;
        for object in loaded.objects.values() {
            match object {
                Object::Dictionary(dict) => {
                    if object_name_eq(dict.get(b"Type").ok(), b"Metadata") {
                        metadata_objects += 1;
                    }
                    if object_name_eq(dict.get(b"Type").ok(), b"EmbeddedFile") {
                        embedded_objects += 1;
                    }
                    if object_name_eq(dict.get(b"S").ok(), b"JavaScript") {
                        javascript_actions += 1;
                    }
                }
                Object::Stream(stream) => {
                    if object_name_eq(stream.dict.get(b"Type").ok(), b"Metadata") {
                        metadata_objects += 1;
                    }
                    if object_name_eq(stream.dict.get(b"Type").ok(), b"EmbeddedFile") {
                        embedded_objects += 1;
                    }
                    if object_name_eq(stream.dict.get(b"S").ok(), b"JavaScript") {
                        javascript_actions += 1;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(metadata_objects, 0);
        assert_eq!(embedded_objects, 0);
        assert_eq!(javascript_actions, 0);

        let page_id = *loaded.get_pages().get(&1).unwrap();
        let page = loaded.get_object(page_id).unwrap().as_dict().unwrap();
        assert!(page.get(b"OpenAction").is_err());
        assert!(page.get(b"AA").is_err());
        let annotations = page.get(b"Annots").unwrap().as_array().unwrap();
        assert_eq!(annotations.len(), 1);
        let annotation_id = annotations[0].as_reference().unwrap();
        let annotation = loaded.get_object(annotation_id).unwrap().as_dict().unwrap();
        assert_eq!(
            annotation.get(b"Subtype").unwrap().as_name().unwrap(),
            b"Link"
        );
        assert_eq!(
            annotation
                .get(b"A")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"S")
                .unwrap()
                .as_name()
                .unwrap(),
            b"URI"
        );

        let root_id = loaded.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let catalog = loaded.get_object(root_id).unwrap().as_dict().unwrap();
        assert!(catalog.get(b"OpenAction").is_err());
        assert!(catalog.get(b"AF").is_err());
        assert!(catalog.get(b"Metadata").is_err());
        assert!(catalog.get(b"Names").is_err());

        let text = loaded.extract_text(&[1, 2]).unwrap();
        assert!(text.contains("Sanitize page 1"));
        assert!(text.contains("Sanitize page 2"));
    }

    #[test]
    fn sanitize_removes_only_requested_categories() {
        let dir = tmpdir("pdf-extra-sanitize-flags");
        let cases = [
            ("metadata", true, false, false, 2, 0, 0, 2),
            ("javascript", false, true, false, 0, 6, 0, 2),
            ("attachments", false, false, true, 0, 0, 4, 1),
        ];
        for (
            name,
            remove_metadata,
            remove_js,
            remove_attachments,
            removed_metadata,
            removed_js,
            removed_attachments,
            remaining_annotations,
        ) in cases
        {
            let input = dir.join(format!("{name}-in.pdf"));
            rich_pdf(&input);
            let mut working = Document::load(&input).unwrap();
            let report =
                apply_sanitize(&mut working, remove_metadata, remove_js, remove_attachments)
                    .unwrap();
            assert_eq!(report.metadata_removed, removed_metadata, "{name}");
            assert_eq!(report.javascript_removed, removed_js, "{name}");
            assert_eq!(report.attachments_removed, removed_attachments, "{name}");
            assert!(report.objects_pruned > 0, "{name}");
            let remaining = remaining_categories(&working);
            assert_eq!(remaining.metadata, !remove_metadata, "{name}");
            assert_eq!(remaining.javascript, !remove_js, "{name}");
            assert_eq!(remaining.attachments, !remove_attachments, "{name}");
            assert_eq!(working.get_pages().len(), 2, "{name}");
            let page_id = *working.get_pages().get(&1).unwrap();
            let page = working.get_object(page_id).unwrap().as_dict().unwrap();
            let annotations = page.get(b"Annots").unwrap().as_array().unwrap().len();
            assert_eq!(annotations, remaining_annotations, "{name}");
        }
    }

    #[test]
    fn sanitize_tool_defaults_to_all_and_honors_individual_flags() {
        let dir = tmpdir("pdf-extra-sanitize-tool");
        let input = dir.join("dirty.pdf");
        rich_pdf(&input);

        let metadata_out = dir.join("metadata-clean.pdf");
        let mut args = sanitize_args(&input, &metadata_out);
        args.remove_metadata = true;
        args.apply = true;
        PdfSanitizeTool { args }.run(&test_ctx()).unwrap();
        let loaded = Document::load(&metadata_out).unwrap();
        assert!(loaded.trailer.get(b"Info").is_err());
        let root_id = loaded.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let catalog = loaded.get_object(root_id).unwrap().as_dict().unwrap();
        assert!(catalog.get(b"OpenAction").is_ok());
        assert!(catalog.get(b"AF").is_ok());

        let all_out = dir.join("all-clean.pdf");
        let mut args = sanitize_args(&input, &all_out);
        args.apply = true;
        PdfSanitizeTool { args }.run(&test_ctx()).unwrap();
        let loaded = Document::load(&all_out).unwrap();
        let remaining = remaining_categories(&loaded);
        assert!(!remaining.metadata);
        assert!(!remaining.javascript);
        assert!(!remaining.attachments);

        let preview = dir.join("preview.pdf");
        let args = sanitize_args(&input, &preview);
        PdfSanitizeTool { args }.run(&test_ctx()).unwrap();
        assert!(!preview.exists());

        let conflict = dir.join("conflict.pdf");
        fs::write(&conflict, b"old").unwrap();
        let mut args = sanitize_args(&input, &conflict);
        args.apply = true;
        let error = PdfSanitizeTool { args }
            .run(&test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(&conflict).unwrap(), b"old");
    }

    #[test]
    fn pdf_tool_dispatches_extra_subcommands() {
        let dir = tmpdir("pdf-extra-pdf-tool");
        let input = dir.join("dirty.pdf");
        rich_pdf(&input);

        let out = dir.join("clean.pdf");
        let mut args = sanitize_args(&input, &out);
        args.apply = true;
        let tool = crate::pdf::PdfTool {
            cmd: crate::pdf::PdfCmd::Sanitize(args),
        };
        tool.run(&test_ctx()).unwrap();
        assert!(out.is_file());

        let text_dir = dir.join("text");
        let mut args = extract_args(&input, Some(&text_dir));
        args.apply = true;
        let tool = crate::pdf::PdfTool {
            cmd: crate::pdf::PdfCmd::Extract(args),
        };
        tool.run(&test_ctx()).unwrap();
        assert!(text_dir.join("dirty.txt").is_file());
        assert!(text_dir.join("dirty.json").is_file());
    }
}
