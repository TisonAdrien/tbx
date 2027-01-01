//! `tbx doc to-md`: convert documents to Markdown plus metadata.
//!
//! Extraction itself is delegated to [`crate::extract`]. This module adds
//! discovery, collision-safe output naming, preview/apply semantics, asset
//! extraction and a JSON metadata sidecar.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use tbx_core::json::emit_json;
use tbx_core::{json_error, Context, Tool};
use walkdir::WalkDir;

use crate::extract::{
    extract_document, is_supported_extension, ExtractEngine, ExtractOptions, ExtractedDocument,
    EXTERNAL_EXTENSIONS, NATIVE_EXTENSIONS,
};
use crate::util::{extension_of, parse_extensions, safe_stem, write_atomic};

/// Document tools.
#[derive(Subcommand, Debug, Clone)]
pub enum DocCmd {
    /// Convert documents to Markdown (and optionally metadata and assets)
    ToMd(DocToMdArgs),
}

/// Convert documents to Markdown.
#[derive(Args, Debug, Clone)]
pub struct DocToMdArgs {
    /// Input files or directories
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,

    /// Output directory. Without it the Markdown is printed to stdout.
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<PathBuf>,

    /// Descend into directories
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Comma-separated extension filter (default: all supported formats)
    #[arg(long, value_name = "LIST")]
    pub ext: Option<String>,

    /// Page selection for PDFs (e.g. 1-3,5)
    #[arg(long, value_name = "RANGE")]
    pub pages: Option<String>,

    /// Extraction engine
    #[arg(long, value_enum, default_value = "auto")]
    pub engine: ExtractEngine,

    /// Extract embedded assets (images, attachments)
    #[arg(long)]
    pub assets: bool,

    /// Try OCR on scanned PDFs
    #[arg(long)]
    pub ocr: bool,

    /// OCR language list (tesseract syntax, e.g. fra+eng)
    #[arg(long, default_value = "eng", value_name = "LANG")]
    pub ocr_lang: String,

    /// Actually write output files (otherwise preview only)
    #[arg(long)]
    pub apply: bool,

    /// Overwrite existing output files and asset directories
    #[arg(long)]
    pub overwrite: bool,
}

/// `tbx doc` implementation.
#[derive(Debug, Clone)]
pub struct DocTool {
    pub cmd: DocCmd,
}

impl Tool for DocTool {
    fn name(&self) -> &'static str {
        "doc"
    }

    fn description(&self) -> &'static str {
        "Convert documents to Markdown and metadata"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            DocCmd::ToMd(args) => run_to_md(args, ctx),
        }
    }
}

/// Every extension supported by the extractor, in a stable order.
pub fn supported_extensions() -> Vec<String> {
    NATIVE_EXTENSIONS
        .iter()
        .chain(EXTERNAL_EXTENSIONS.iter())
        .map(|ext| ext.to_string())
        .collect()
}

/// Resolve the `--ext` filter (default: every supported extension).
///
/// Unknown extensions are rejected so a typo cannot silently select nothing.
pub fn enabled_extensions(spec: Option<&str>) -> Result<Vec<String>> {
    match spec {
        None => Ok(supported_extensions()),
        Some(spec) => {
            let parsed = parse_extensions(&[spec.to_string()]);
            if parsed.is_empty() {
                bail!(
                    "--ext must name at least one extension (supported: {})",
                    supported_extensions().join(", ")
                );
            }
            for ext in &parsed {
                if !is_supported_extension(ext) {
                    bail!(
                        "unsupported extension '{ext}' in --ext (supported: {})",
                        supported_extensions().join(", ")
                    );
                }
            }
            Ok(parsed)
        }
    }
}

/// One input document discovered from the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocInput {
    pub path: PathBuf,
    /// Whether the path was named explicitly (as opposed to found in a directory).
    pub explicit: bool,
}

/// Result of input discovery, including non-fatal diagnostics.
#[derive(Debug, Default, Clone)]
pub struct DocCollection {
    pub inputs: Vec<DocInput>,
    pub warnings: Vec<String>,
}

/// Discover input documents, honoring `--recursive` and the extension filter.
///
/// Explicit files with an unsupported extension are an error; explicit files
/// excluded by `--ext` are skipped with a warning. Files found below a directory
/// that do not match the filter are silently ignored (that is the filter's job).
pub fn collect_inputs(
    paths: &[PathBuf],
    recursive: bool,
    extensions: &[String],
) -> Result<DocCollection> {
    let mut collection = DocCollection::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for path in paths {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("{} does not exist", path.display());
            }
            Err(error) => {
                bail!("cannot access {}: {error}", path.display());
            }
        };

        if metadata.is_dir() {
            if !recursive {
                bail!("{} is a directory (use --recursive)", path.display());
            }
            for entry in WalkDir::new(path).follow_links(false).sort_by_file_name() {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        collection
                            .warnings
                            .push(format!("cannot read directory entry: {error}"));
                        continue;
                    }
                };
                let entry_path = entry.path();
                if entry.file_type().is_dir() {
                    continue;
                }
                if entry.file_type().is_symlink() {
                    match fs::metadata(entry_path) {
                        Ok(target) if target.is_file() => {}
                        Ok(target) if target.is_dir() => {
                            collection.warnings.push(format!(
                                "skipping symlinked directory {} (not followed)",
                                entry_path.display()
                            ));
                            continue;
                        }
                        _ => {
                            collection
                                .warnings
                                .push(format!("skipping broken symlink {}", entry_path.display()));
                            continue;
                        }
                    }
                } else if !entry.file_type().is_file() {
                    continue;
                }
                let ext = extension_of(entry_path).unwrap_or_default();
                if !extensions.iter().any(|enabled| enabled == &ext) {
                    continue;
                }
                let key = normalized_key(entry_path);
                if seen.insert(key) {
                    collection.inputs.push(DocInput {
                        path: entry_path.to_path_buf(),
                        explicit: false,
                    });
                }
            }
        } else if metadata.is_file() {
            let ext = extension_of(path).unwrap_or_default();
            let supported = if ext.is_empty() {
                false
            } else {
                is_supported_extension(&ext)
            };
            if !supported {
                bail!(
                    "unsupported document format: {} (supported: {})",
                    path.display(),
                    supported_extensions().join(", ")
                );
            }
            if !extensions.iter().any(|enabled| enabled == &ext) {
                collection.warnings.push(format!(
                    "skipping {}: extension '{ext}' is not enabled by --ext",
                    path.display()
                ));
                continue;
            }
            let key = normalized_key(path);
            if seen.insert(key) {
                collection.inputs.push(DocInput {
                    path: path.clone(),
                    explicit: true,
                });
            }
        } else {
            bail!("{} is not a regular file or directory", path.display());
        }
    }

    Ok(collection)
}

/// Lexical key used to deduplicate inputs (falls back to the path as given).
fn normalized_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Build extraction options from the command line.
pub fn extract_options(args: &DocToMdArgs) -> ExtractOptions {
    ExtractOptions {
        pages: args.pages.clone(),
        ocr: args.ocr,
        ocr_lang: args.ocr_lang.clone(),
        engine: args.engine,
        assets: args.assets,
    }
}

/// Extract one document with the options from `args`.
pub fn extract_with_args(args: &DocToMdArgs, path: &Path) -> Result<ExtractedDocument> {
    extract_document(path, &extract_options(args))
}

/// Planned output paths for one input document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocOutputPlan {
    pub source: PathBuf,
    /// Collision-safe base name (without extension).
    pub stem: String,
    pub markdown: PathBuf,
    pub metadata: PathBuf,
    pub assets_dir: PathBuf,
}

impl DocOutputPlan {
    /// File name of the Markdown output (e.g. `report.md`).
    pub fn markdown_file(&self) -> String {
        file_name_string(&self.markdown)
    }

    /// File name of the metadata sidecar (e.g. `report.json`).
    pub fn metadata_file(&self) -> String {
        file_name_string(&self.metadata)
    }

    /// Directory name of the assets (e.g. `report.assets`).
    pub fn assets_dir_name(&self) -> String {
        file_name_string(&self.assets_dir)
    }
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Build collision-safe output plans for the given inputs.
///
/// Two inputs with the same stem get `-2`, `-3`, ... suffixes in input order.
pub fn plan_outputs(inputs: &[PathBuf], output_dir: &Path) -> Vec<DocOutputPlan> {
    let mut used: HashSet<String> = HashSet::new();
    let mut plans = Vec::with_capacity(inputs.len());
    for input in inputs {
        let base = safe_stem(input);
        let mut stem = base.clone();
        let mut counter = 2usize;
        while !used.insert(stem.clone()) {
            stem = format!("{base}-{counter}");
            counter += 1;
        }
        plans.push(DocOutputPlan {
            source: input.clone(),
            markdown: output_dir.join(format!("{stem}.md")),
            metadata: output_dir.join(format!("{stem}.json")),
            assets_dir: output_dir.join(format!("{stem}.assets")),
            stem,
        });
    }
    plans
}

/// Existing output paths that would be replaced, given the overwrite policy.
pub fn conflicting_outputs(plans: &[DocOutputPlan], assets: bool) -> Vec<PathBuf> {
    let mut conflicts = Vec::new();
    for plan in plans {
        if plan.markdown.exists() {
            conflicts.push(plan.markdown.clone());
        }
        if plan.metadata.exists() {
            conflicts.push(plan.metadata.clone());
        }
        if assets && plan.assets_dir.exists() {
            conflicts.push(plan.assets_dir.clone());
        }
    }
    conflicts
}

/// JSON data printed for a document when no output directory is used.
pub fn stdout_json_data(doc: &ExtractedDocument) -> Value {
    json!({
        "source": doc.source.to_string_lossy(),
        "markdown": doc.markdown,
        "metadata": doc.to_json(),
    })
}

/// An asset written (or planned to be written) below `<stem>.assets/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenAsset {
    /// Original asset name as reported by the extractor.
    pub name: String,
    /// File name inside the assets directory (sanitized and unique).
    pub file_name: String,
    pub media_type: String,
    pub bytes: usize,
    /// Manifest-style relative path: `<stem>.assets/<file_name>`.
    pub path: String,
}

/// Assign sanitized, unique file names to the assets of a document.
pub fn planned_assets(
    plan: &DocOutputPlan,
    doc: &ExtractedDocument,
    assets_enabled: bool,
) -> Vec<WrittenAsset> {
    if !assets_enabled {
        return Vec::new();
    }
    let dir_name = plan.assets_dir_name();
    let mut used: HashSet<String> = HashSet::new();
    doc.assets
        .iter()
        .map(|asset| {
            let file_name = unique_asset_name(&asset.name, &mut used);
            WrittenAsset {
                name: asset.name.clone(),
                file_name: file_name.clone(),
                media_type: asset.media_type.clone(),
                bytes: asset.data.len(),
                path: format!("{dir_name}/{file_name}"),
            }
        })
        .collect()
}

/// Sanitize an asset name and make it unique within the assets directory.
pub fn unique_asset_name(name: &str, used: &mut HashSet<String>) -> String {
    let raw = Path::new(name)
        .file_name()
        .map(|part| part.to_string_lossy().to_string())
        .unwrap_or_else(|| "asset".to_string());
    let sanitized: String = raw
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('-').to_string();
    let sanitized = if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        "asset".to_string()
    } else {
        sanitized
    };

    if used.insert(sanitized.clone()) {
        return sanitized;
    }
    // Split a trailing extension so `photo.png` becomes `photo-2.png`.
    let (stem, extension) = match sanitized.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => {
            (stem.to_string(), Some(extension.to_string()))
        }
        _ => (sanitized.clone(), None),
    };
    let mut counter = 2usize;
    loop {
        let candidate = match &extension {
            Some(extension) => format!("{stem}-{counter}.{extension}"),
            None => format!("{stem}-{counter}"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
        counter += 1;
    }
}

/// Build the metadata sidecar for one document.
///
/// The sidecar includes everything from [`ExtractedDocument::to_json`] plus
/// output references (`markdown_file`, `assets_dir` and per-asset `path`).
pub fn metadata_sidecar(
    doc: &ExtractedDocument,
    markdown_file: &str,
    assets_dir: Option<&str>,
    assets: &[WrittenAsset],
) -> Value {
    let mut value = doc.to_json();
    if let Some(object) = value.as_object_mut() {
        object.insert("markdown_file".to_string(), json!(markdown_file));
        object.insert(
            "assets_dir".to_string(),
            match assets_dir {
                Some(dir) => json!(dir),
                None => Value::Null,
            },
        );
        if assets_dir.is_some() {
            object.insert(
                "assets".to_string(),
                Value::Array(
                    assets
                        .iter()
                        .map(|asset| {
                            json!({
                                "name": asset.name,
                                "file": asset.file_name,
                                "media_type": asset.media_type,
                                "bytes": asset.bytes,
                                "path": asset.path,
                            })
                        })
                        .collect(),
                ),
            );
        }
    }
    value
}

/// Report payload for one document in `-o` mode.
pub fn output_json_data(
    status: &str,
    plan: &DocOutputPlan,
    doc: &ExtractedDocument,
    assets_dir: Option<&str>,
    assets: &[WrittenAsset],
    metadata: &Value,
) -> Value {
    json!({
        "status": status,
        "source": doc.source.to_string_lossy(),
        "markdown_path": plan.markdown.to_string_lossy(),
        "metadata_path": plan.metadata.to_string_lossy(),
        "assets_dir": assets_dir,
        "engine": doc.engine,
        "format": doc.format,
        "pages": doc.pages,
        "title": doc.title,
        "markdown_bytes": doc.markdown.len(),
        "metadata": metadata,
        "assets": assets.iter().map(|asset| json!({
            "name": asset.name,
            "file": asset.file_name,
            "media_type": asset.media_type,
            "bytes": asset.bytes,
            "path": asset.path,
        })).collect::<Vec<_>>(),
    })
}

/// Extract and write one document to its planned outputs.
///
/// Returns the metadata sidecar and the assets that were written.
pub fn write_document_outputs(
    plan: &DocOutputPlan,
    doc: &ExtractedDocument,
    assets_enabled: bool,
    overwrite: bool,
) -> Result<(Value, Vec<WrittenAsset>)> {
    if !overwrite {
        for target in [&plan.markdown, &plan.metadata] {
            if target.exists() {
                bail!(
                    "{} already exists (use --overwrite to replace it)",
                    target.display()
                );
            }
        }
        if assets_enabled && plan.assets_dir.exists() {
            bail!(
                "{} already exists (use --overwrite to replace it)",
                plan.assets_dir.display()
            );
        }
    }

    let assets = planned_assets(plan, doc, assets_enabled);
    let assets_dir = if assets.is_empty() {
        None
    } else {
        let dir = &plan.assets_dir;
        if dir.exists() {
            if dir.is_dir() {
                fs::remove_dir_all(dir)
                    .map_err(|error| anyhow::anyhow!("remove {}: {error}", dir.display()))?;
            } else {
                fs::remove_file(dir)
                    .map_err(|error| anyhow::anyhow!("remove {}: {error}", dir.display()))?;
            }
        }
        fs::create_dir_all(dir)
            .map_err(|error| anyhow::anyhow!("create {}: {error}", dir.display()))?;
        Some(plan.assets_dir_name())
    };

    for (asset, written) in doc.assets.iter().zip(assets.iter()) {
        if assets_dir.is_some() {
            write_atomic(&plan.assets_dir.join(&written.file_name), &asset.data)?;
        }
    }

    let metadata = metadata_sidecar(doc, &plan.markdown_file(), assets_dir.as_deref(), &assets);
    let mut metadata_bytes = serde_json::to_vec_pretty(&metadata)?;
    metadata_bytes.push(b'\n');
    write_atomic(&plan.metadata, &metadata_bytes)?;
    write_atomic(&plan.markdown, doc.markdown.as_bytes())?;

    Ok((metadata, assets))
}

fn warn_human(ctx: &Context, message: &str) {
    if !ctx.quiet && !ctx.json {
        eprintln!("warning: {message}");
    }
}

fn run_to_md(args: &DocToMdArgs, ctx: &Context) -> Result<()> {
    let extensions = enabled_extensions(args.ext.as_deref())?;
    let collection = collect_inputs(&args.paths, args.recursive, &extensions)?;
    for warning in &collection.warnings {
        warn_human(ctx, warning);
    }
    if collection.inputs.is_empty() {
        bail!("no supported documents found");
    }

    // `-o -` means stdout, like other tbx tools.
    let output_dir = args
        .output
        .as_deref()
        .filter(|path| *path != Path::new("-"));

    let output_dir = match output_dir {
        Some(dir) => dir,
        None => return run_stdout(args, &collection.inputs, ctx),
    };

    let input_paths: Vec<PathBuf> = collection
        .inputs
        .iter()
        .map(|input| input.path.clone())
        .collect();
    let plans = plan_outputs(&input_paths, output_dir);

    let conflicts = conflicting_outputs(&plans, args.assets);
    if !conflicts.is_empty() && !args.overwrite {
        let listed = conflicts
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        bail!("refusing to overwrite existing output(s) without --overwrite: {listed}");
    }

    let apply = args.apply && !ctx.dry_run;
    if args.apply && ctx.dry_run && !ctx.json && !ctx.quiet {
        ctx.say(
            "Preview only: --apply is ignored because --dry-run is active; no file was written.",
        );
    }

    let mut completed = 0usize;
    for (input, plan) in collection.inputs.iter().zip(plans.iter()) {
        let doc = match extract_with_args(args, &input.path) {
            Ok(doc) => doc,
            Err(error) => {
                let message = format!("{}: {error}", input.path.display());
                if ctx.json {
                    json_error(
                        &json!({
                            "source": input.path.to_string_lossy(),
                            "status": "error",
                            "error": error.to_string(),
                        }),
                        &message,
                    );
                } else {
                    eprintln!("error: {message}");
                }
                if !ctx.continue_on_error_flag() {
                    return Err(error);
                }
                continue;
            }
        };

        let (metadata, assets) = if apply {
            match write_document_outputs(plan, &doc, args.assets, args.overwrite) {
                Ok(result) => result,
                Err(error) => {
                    let message = format!("{}: {error}", plan.markdown.display());
                    if ctx.json {
                        json_error(
                            &json!({
                                "source": input.path.to_string_lossy(),
                                "status": "error",
                                "error": error.to_string(),
                            }),
                            &message,
                        );
                    } else {
                        eprintln!("error: {message}");
                    }
                    if !ctx.continue_on_error_flag() {
                        return Err(error);
                    }
                    continue;
                }
            }
        } else {
            let assets = planned_assets(plan, &doc, args.assets);
            let assets_dir = (!assets.is_empty()).then(|| plan.assets_dir_name());
            let metadata =
                metadata_sidecar(&doc, &plan.markdown_file(), assets_dir.as_deref(), &assets);
            (metadata, assets)
        };
        let assets_dir = (!assets.is_empty()).then(|| plan.assets_dir_name());
        let status = if apply { "written" } else { "preview" };

        for warning in &doc.warnings {
            warn_human(ctx, &format!("{}: {warning}", input.path.display()));
        }

        if ctx.json {
            emit_json(
                &output_json_data(
                    status,
                    plan,
                    &doc,
                    assets_dir.as_deref(),
                    &assets,
                    &metadata,
                ),
                true,
                &doc.warnings,
                &[],
            );
        } else if apply {
            ctx.say(&format!(
                "Wrote {} (+ {}, {} asset(s)) [engine {}, {} page(s)]",
                plan.markdown.display(),
                plan.metadata_file(),
                assets.len(),
                doc.engine,
                doc.pages
            ));
        } else {
            ctx.say(&format!(
                "Preview: would write {} (+ {}, {} asset(s)) [engine {}, {} page(s)] (use --apply)",
                plan.markdown.display(),
                plan.metadata_file(),
                assets.len(),
                doc.engine,
                doc.pages
            ));
        }
        completed += 1;
    }

    if completed == 0 {
        bail!("no documents were converted");
    }
    Ok(())
}

fn run_stdout(args: &DocToMdArgs, inputs: &[DocInput], ctx: &Context) -> Result<()> {
    let multiple = inputs.len() > 1;
    let mut completed = 0usize;
    for input in inputs {
        let doc = match extract_with_args(args, &input.path) {
            Ok(doc) => doc,
            Err(error) => {
                let message = format!("{}: {error}", input.path.display());
                if ctx.json {
                    json_error(
                        &json!({
                            "source": input.path.to_string_lossy(),
                            "status": "error",
                            "error": error.to_string(),
                        }),
                        &message,
                    );
                } else {
                    eprintln!("error: {message}");
                }
                if !ctx.continue_on_error_flag() {
                    return Err(error);
                }
                continue;
            }
        };

        if ctx.json {
            emit_json(&stdout_json_data(&doc), true, &doc.warnings, &[]);
        } else {
            for warning in &doc.warnings {
                warn_human(ctx, &format!("{}: {warning}", input.path.display()));
            }
            let mut stdout = io::stdout().lock();
            if multiple {
                writeln!(stdout, "<!-- tbx:doc: {} -->", doc.source.to_string_lossy())
                    .map_err(|error| anyhow::anyhow!("write stdout: {error}"))?;
            }
            stdout
                .write_all(doc.markdown.as_bytes())
                .map_err(|error| anyhow::anyhow!("write stdout: {error}"))?;
            if !doc.markdown.ends_with('\n') {
                stdout
                    .write_all(b"\n")
                    .map_err(|error| anyhow::anyhow!("write stdout: {error}"))?;
            }
            if multiple {
                stdout
                    .write_all(b"\n")
                    .map_err(|error| anyhow::anyhow!("write stdout: {error}"))?;
            }
            stdout
                .flush()
                .map_err(|error| anyhow::anyhow!("flush stdout: {error}"))?;
        }
        completed += 1;
    }

    if completed == 0 {
        bail!("no documents were converted");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{ExtractedAsset, ExtractedDocument};
    use crate::test_support::{test_ctx, tmpdir, write_test_image};
    use serde_json::Map;
    use std::fs;
    use std::sync::Mutex;

    // stdout is process-global; tests that could print to it are serialized.
    static STDOUT_LOCK: Mutex<()> = Mutex::new(());

    fn base_args(paths: Vec<PathBuf>) -> DocToMdArgs {
        DocToMdArgs {
            paths,
            output: None,
            recursive: false,
            ext: None,
            pages: None,
            engine: ExtractEngine::Auto,
            assets: false,
            ocr: false,
            ocr_lang: "eng".to_string(),
            apply: false,
            overwrite: false,
        }
    }

    fn run_doc(args: DocToMdArgs, ctx: &Context) -> Result<()> {
        let _guard = STDOUT_LOCK.lock().unwrap();
        DocTool {
            cmd: DocCmd::ToMd(args),
        }
        .run(ctx)
    }

    #[test]
    fn html_and_txt_are_converted_and_written() {
        let dir = tmpdir("doc-apply");
        let html = dir.join("page.html");
        fs::write(
            &html,
            "<html><head><title>My Page</title></head><body><h1>Hello</h1><p>World</p></body></html>",
        )
        .unwrap();
        let txt = dir.join("notes.txt");
        fs::write(&txt, "Plain notes\n").unwrap();

        let out = dir.join("out");
        let mut args = base_args(vec![html.clone(), txt.clone()]);
        args.output = Some(out.clone());
        args.apply = true;
        run_doc(args, &test_ctx()).unwrap();

        let md = fs::read_to_string(out.join("page.md")).unwrap();
        assert!(md.contains("# Hello"));
        assert!(md.contains("World"));
        assert_eq!(
            fs::read_to_string(out.join("notes.md")).unwrap(),
            "Plain notes\n"
        );

        let meta: Value =
            serde_json::from_str(&fs::read_to_string(out.join("page.json")).unwrap()).unwrap();
        assert_eq!(meta["source"], html.to_string_lossy().as_ref());
        assert_eq!(meta["format"], "html");
        assert_eq!(meta["title"], "My Page");
        assert_eq!(meta["engine"], "native");
        assert_eq!(meta["markdown_file"], "page.md");
        assert!(meta["pages"].is_number());
        assert!(meta["markdown_bytes"].as_u64().unwrap() > 0);
        assert!(meta["warnings"].is_array());
        assert!(meta["assets"].is_array());
        assert!(meta["assets_dir"].is_null());
        assert!(out.join("notes.json").exists());
    }

    #[test]
    fn output_is_preview_only_without_apply_and_dry_run_wins() {
        let dir = tmpdir("doc-preview");
        let txt = dir.join("doc.txt");
        fs::write(&txt, "hello").unwrap();
        let out = dir.join("out");

        let mut args = base_args(vec![txt.clone()]);
        args.output = Some(out.clone());
        run_doc(args.clone(), &test_ctx()).unwrap();
        assert!(
            !out.exists(),
            "preview must not create the output directory"
        );

        args.apply = true;
        let mut ctx = test_ctx();
        ctx.dry_run = true;
        run_doc(args, &ctx).unwrap();
        assert!(!out.exists(), "--dry-run must win over --apply");
    }

    #[test]
    fn existing_targets_require_overwrite() {
        let dir = tmpdir("doc-overwrite");
        let txt = dir.join("doc.txt");
        fs::write(&txt, "hello").unwrap();
        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("doc.md"), "old").unwrap();

        let mut args = base_args(vec![txt.clone()]);
        args.output = Some(out.clone());
        args.apply = true;
        let error = run_doc(args.clone(), &test_ctx()).unwrap_err().to_string();
        assert!(error.contains("--overwrite"), "{error}");
        assert_eq!(fs::read_to_string(out.join("doc.md")).unwrap(), "old");

        args.overwrite = true;
        run_doc(args, &test_ctx()).unwrap();
        assert!(fs::read_to_string(out.join("doc.md"))
            .unwrap()
            .contains("hello"));
    }

    #[test]
    fn recursive_discovery_honors_ext_filter() {
        let dir = tmpdir("doc-ext");
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.join("a.html"), "<p>alpha</p>").unwrap();
        fs::write(nested.join("b.txt"), "beta").unwrap();
        fs::write(nested.join("c.md"), "# gamma").unwrap();
        fs::write(nested.join("ignored.png"), [0u8; 4]).unwrap();

        let out = dir.join("out");
        let mut args = base_args(vec![dir.clone()]);
        args.recursive = true;
        args.ext = Some("html".to_string());
        args.output = Some(out.clone());
        args.apply = true;
        run_doc(args, &test_ctx()).unwrap();

        assert!(out.join("a.md").exists());
        assert!(!out.join("b.md").exists());
        assert!(!out.join("c.md").exists());
        assert!(!out.join("ignored.md").exists());
    }

    #[test]
    fn explicit_unsupported_file_is_an_error() {
        let dir = tmpdir("doc-unsupported");
        let unknown = dir.join("image.png");
        fs::write(&unknown, [0u8, 1, 2]).unwrap();
        let error = run_doc(base_args(vec![unknown]), &test_ctx())
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsupported document format"), "{error}");
    }

    #[test]
    fn collision_safe_names_are_assigned() {
        let dir = tmpdir("doc-collision");
        let out = dir.join("out");
        let plans = plan_outputs(
            &[
                dir.join("a/report.html"),
                dir.join("b/report.html"),
                dir.join("c/report.md"),
            ],
            &out,
        );
        assert_eq!(plans[0].markdown, out.join("report.md"));
        assert_eq!(plans[1].markdown, out.join("report-2.md"));
        assert_eq!(plans[2].markdown, out.join("report-3.md"));
        assert_eq!(plans[0].metadata, out.join("report.json"));
        assert_eq!(plans[0].assets_dir, out.join("report.assets"));
    }

    #[test]
    fn metadata_sidecar_includes_assets_and_output_references() {
        let doc = ExtractedDocument {
            source: PathBuf::from("input.html"),
            format: "html".to_string(),
            title: Some("Title".to_string()),
            author: None,
            language: Some("en".to_string()),
            pages: 1,
            markdown: "# Title\n".to_string(),
            metadata: Map::new(),
            warnings: vec!["scanned pdf warning".to_string()],
            engine: "native".to_string(),
            assets: vec![ExtractedAsset {
                name: "image 1.png".to_string(),
                media_type: "image/png".to_string(),
                data: vec![1, 2, 3],
            }],
        };
        let plan = plan_outputs(std::slice::from_ref(&doc.source), Path::new("out")).remove(0);
        let assets = planned_assets(&plan, &doc, true);
        assert_eq!(assets[0].file_name, "image-1.png");
        assert_eq!(assets[0].path, "input.assets/image-1.png");
        let metadata = metadata_sidecar(&doc, "input.md", Some("input.assets"), &assets);
        assert_eq!(metadata["markdown_file"], "input.md");
        assert_eq!(metadata["assets_dir"], "input.assets");
        assert_eq!(metadata["assets"][0]["path"], "input.assets/image-1.png");
        assert_eq!(metadata["assets"][0]["name"], "image 1.png");
        assert_eq!(metadata["warnings"][0], "scanned pdf warning");
        assert!(metadata.get("markdown").is_none());
    }

    #[test]
    fn unique_asset_names_are_sanitized() {
        let mut used = HashSet::new();
        assert_eq!(unique_asset_name("a b.png", &mut used), "a-b.png");
        assert_eq!(unique_asset_name("a b.png", &mut used), "a-b-2.png");
        assert_eq!(unique_asset_name("../evil.png", &mut used), "evil.png");
        assert_eq!(unique_asset_name("..", &mut used), "asset");
    }

    #[test]
    fn assets_are_written_with_metadata_references() {
        let dir = tmpdir("doc-assets");
        write_test_image(&dir.join("picture.png"));
        let html = dir.join("page.html");
        fs::write(
            &html,
            "<html><body><h1>Pic</h1><img src=\"picture.png\"></body></html>",
        )
        .unwrap();
        let out = dir.join("out");
        let mut args = base_args(vec![html]);
        args.output = Some(out.clone());
        args.assets = true;
        args.apply = true;
        run_doc(args, &test_ctx()).unwrap();

        assert!(out.join("page.assets/picture.png").exists());
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(out.join("page.json")).unwrap()).unwrap();
        assert_eq!(meta["assets_dir"], "page.assets");
        assert_eq!(meta["assets"][0]["file"], "picture.png");
        assert_eq!(meta["assets"][0]["path"], "page.assets/picture.png");
        assert!(meta["assets"][0]["bytes"].as_u64().unwrap() > 0);
    }

    #[test]
    fn stdout_json_data_contains_markdown_and_metadata() {
        let doc = ExtractedDocument {
            source: PathBuf::from("a.txt"),
            format: "txt".to_string(),
            title: None,
            author: None,
            language: None,
            pages: 1,
            markdown: "hello\n".to_string(),
            metadata: Map::new(),
            warnings: Vec::new(),
            engine: "native".to_string(),
            assets: Vec::new(),
        };
        let data = stdout_json_data(&doc);
        assert_eq!(data["markdown"], "hello\n");
        assert_eq!(data["metadata"]["format"], "txt");
        assert_eq!(data["metadata"]["engine"], "native");
        assert_eq!(data["source"], "a.txt");
    }

    #[test]
    fn ext_filter_validation() {
        assert!(enabled_extensions(None)
            .unwrap()
            .contains(&"pdf".to_string()));
        assert!(enabled_extensions(None)
            .unwrap()
            .contains(&"doc".to_string()));
        assert_eq!(
            enabled_extensions(Some("html,.md")).unwrap(),
            vec!["html".to_string(), "md".to_string()]
        );
        let error = enabled_extensions(Some("nope")).unwrap_err().to_string();
        assert!(error.contains("unsupported extension"), "{error}");
        assert!(enabled_extensions(Some(",")).is_err());
    }
}
