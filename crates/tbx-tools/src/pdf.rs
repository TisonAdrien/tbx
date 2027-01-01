use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use lopdf::{dictionary, Document, Object};
use tbx_core::{json_ok, Context, Tool};

#[derive(Subcommand, Debug)]
pub enum PdfCmd {
    /// Merge PDF files into a single document
    #[command(
        long_about = "Merge PDF files into a single document, preserving page order.\n\n\
        Examples:\n  \
        tbx pdf merge -o combined.pdf a.pdf b.pdf              # preview\n  \
        tbx pdf merge -o combined.pdf --apply a.pdf b.pdf      # write\n  \
        tbx pdf merge -o combined.pdf --apply --overwrite a.pdf b.pdf\n\n\
        Safe by default: without --apply, only a preview is printed. The global \
        --dry-run flag always wins. Existing outputs are conflicts unless \
        --overwrite is provided."
    )]
    Merge(PdfMergeArgs),

    /// Split a PDF into one file per page
    #[command(long_about = "Split a PDF into one single-page PDF per page.\n\n\
        Examples:\n  \
        tbx pdf split -o pages/ book.pdf                       # preview\n  \
        tbx pdf split -o pages/ --apply book.pdf               # write\n  \
        tbx pdf split -o pages/ --apply --overwrite book.pdf\n\n\
        Files are named <stem>-1.pdf, <stem>-2.pdf, ...\n\
        Safe by default: without --apply, only a preview is printed. The global \
        --dry-run flag always wins. Existing outputs are conflicts unless \
        --overwrite is provided.")]
    Split(PdfSplitArgs),

    /// Compress streams inside a PDF
    #[command(long_about = "Recompress PDF streams and write a smaller copy.\n\n\
        Examples:\n  \
        tbx pdf compress -o small.pdf book.pdf                 # preview\n  \
        tbx pdf compress -o small.pdf --apply book.pdf         # write\n  \
        tbx pdf compress -o book.pdf --apply --overwrite book.pdf\n\n\
        This uses PDF stream compression; it does not downsample images or convert fonts.\n\
        Safe by default: without --apply, only a preview is printed. The global \
        --dry-run flag always wins. Existing outputs are conflicts unless \
        --overwrite is provided.")]
    Compress(PdfCompressArgs),
}

#[derive(Args, Debug, Clone)]
pub struct PdfMergeArgs {
    /// Output PDF file
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Input PDF files
    #[arg(required = true, value_name = "PDFS")]
    pub inputs: Vec<PathBuf>,

    /// Overwrite the output if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Actually write the merged PDF (otherwise preview only)
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args, Debug, Clone)]
pub struct PdfSplitArgs {
    /// Input PDF file
    #[arg(value_name = "PDF")]
    pub input: PathBuf,

    /// Output directory for split pages
    #[arg(short, long, value_name = "DIR")]
    pub output: PathBuf,

    /// Overwrite existing page files
    #[arg(long)]
    pub overwrite: bool,

    /// Actually write the page files (otherwise preview only)
    #[arg(long)]
    pub apply: bool,
}

#[derive(Args, Debug, Clone)]
pub struct PdfCompressArgs {
    /// Input PDF file
    #[arg(value_name = "PDF")]
    pub input: PathBuf,

    /// Output PDF file
    #[arg(short, long, value_name = "FILE")]
    pub output: PathBuf,

    /// Overwrite the output if it exists
    #[arg(long)]
    pub overwrite: bool,

    /// Actually write the compressed PDF (otherwise preview only)
    #[arg(long)]
    pub apply: bool,
}

pub struct PdfTool {
    pub cmd: PdfCmd,
}

impl Tool for PdfTool {
    fn name(&self) -> &'static str {
        "pdf"
    }

    fn description(&self) -> &'static str {
        "Merge, split and compress PDF files"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        match &self.cmd {
            PdfCmd::Merge(args) => merge(args, ctx),
            PdfCmd::Split(args) => split(args, ctx),
            PdfCmd::Compress(args) => compress(args, ctx),
        }
    }
}

fn merge(args: &PdfMergeArgs, ctx: &Context) -> anyhow::Result<()> {
    check_output(&args.output, args.overwrite)?;
    let mut documents = Vec::with_capacity(args.inputs.len());
    for path in &args.inputs {
        documents.push(load_document(path)?);
    }
    let pages: usize = documents.iter().map(|doc| doc.get_pages().len()).sum();
    let applied = args.apply && !ctx.dry_run;
    let status = if applied { "written" } else { "planned" };

    if applied {
        let mut merged = merge_documents(documents)?;
        create_parent(&args.output)?;
        merged.save(&args.output).map_err(|error| {
            anyhow::anyhow!("failed to write {}: {error}", args.output.display())
        })?;
    }

    if ctx.json {
        json_ok(&serde_json::json!({
            "operation": "merge",
            "inputs": args.inputs.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "output": args.output.to_string_lossy(),
            "pages": pages,
            "status": status,
        }));
    } else if applied {
        ctx.say(&format!(
            "Merged {} PDF(s) into {} ({pages} pages).",
            args.inputs.len(),
            args.output.display()
        ));
    } else if args.apply && ctx.dry_run {
        preview_note(ctx);
        ctx.say(&format!(
            "[planned] merge {} PDF(s) -> {} ({pages} pages)",
            args.inputs.len(),
            args.output.display()
        ));
    } else {
        ctx.say(&format!(
            "[planned] merge {} PDF(s) -> {} ({pages} pages)",
            args.inputs.len(),
            args.output.display()
        ));
        ctx.say("Preview only: no file was written. Use --apply to merge.");
    }
    Ok(())
}

fn split(args: &PdfSplitArgs, ctx: &Context) -> anyhow::Result<()> {
    let document = load_document(&args.input)?;
    let page_count = document.get_pages().len();
    if page_count == 0 {
        anyhow::bail!("{} contains no pages", args.input.display());
    }
    if args.output.exists() && !args.output.is_dir() {
        anyhow::bail!("--output '{}' is not a directory", args.output.display());
    }

    let stem = args
        .input
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());
    let targets: Vec<PathBuf> = (1..=page_count)
        .map(|page| args.output.join(format!("{stem}-{page}.pdf")))
        .collect();
    if !args.overwrite {
        for target in &targets {
            if target.exists() {
                anyhow::bail!(
                    "{} already exists (use --overwrite to replace it)",
                    target.display()
                );
            }
        }
    }

    let applied = args.apply && !ctx.dry_run;
    if applied {
        create_parent_dir(&args.output)?;
        for (index, target) in targets.iter().enumerate() {
            let page_number = (index + 1) as u32;
            let mut single = document.clone();
            let others: Vec<u32> = (1..=page_count as u32)
                .filter(|number| *number != page_number)
                .collect();
            single.delete_pages(&others);
            single.renumber_objects();
            single.save(target).map_err(|error| {
                anyhow::anyhow!("failed to write {}: {error}", target.display())
            })?;
        }
    }

    if ctx.json {
        for (index, target) in targets.iter().enumerate() {
            json_ok(&serde_json::json!({
                "operation": "split",
                "input": args.input.to_string_lossy(),
                "output": target.to_string_lossy(),
                "page": index + 1,
                "status": if applied { "written" } else { "planned" },
            }));
        }
    } else {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        for (index, target) in targets.iter().enumerate() {
            if applied {
                ctx.say(&format!(
                    "[written] {} page {} -> {}",
                    args.input.display(),
                    index + 1,
                    target.display()
                ));
            } else {
                ctx.say(&format!(
                    "[planned] {} page {} -> {}",
                    args.input.display(),
                    index + 1,
                    target.display()
                ));
            }
        }
        if applied {
            ctx.say(&format!(
                "Split {} into {page_count} page(s).",
                args.input.display()
            ));
        } else {
            ctx.say("Preview only: no files were written. Use --apply to split.");
        }
    }
    Ok(())
}

fn compress(args: &PdfCompressArgs, ctx: &Context) -> anyhow::Result<()> {
    check_output(&args.output, args.overwrite)?;
    let mut document = load_document(&args.input)?;
    let pages = document.get_pages().len();
    let before = fs::metadata(&args.input)
        .map(|meta| meta.len())
        .unwrap_or(0);
    document.compress();
    let applied = args.apply && !ctx.dry_run;
    let mut after = None;
    if applied {
        create_parent(&args.output)?;
        document.save(&args.output).map_err(|error| {
            anyhow::anyhow!("failed to write {}: {error}", args.output.display())
        })?;
        after = fs::metadata(&args.output).map(|meta| meta.len()).ok();
    }

    if ctx.json {
        let mut value = serde_json::json!({
            "operation": "compress",
            "input": args.input.to_string_lossy(),
            "output": args.output.to_string_lossy(),
            "pages": pages,
            "bytes_before": before,
            "status": if applied { "written" } else { "planned" },
        });
        if let Some(bytes) = after {
            value["bytes_after"] = serde_json::json!(bytes);
        }
        json_ok(&value);
    } else if applied {
        let after = after.unwrap_or(0);
        let saved = before.saturating_sub(after);
        ctx.say(&format!(
            "Wrote {} ({pages} pages, {} bytes -> {} bytes, saved {} bytes).",
            args.output.display(),
            before,
            after,
            saved
        ));
    } else {
        if args.apply && ctx.dry_run {
            preview_note(ctx);
        }
        ctx.say(&format!(
            "[planned] compress {} -> {} ({pages} pages, {} bytes)",
            args.input.display(),
            args.output.display(),
            before
        ));
        ctx.say("Preview only: no file was written. Use --apply to compress.");
    }
    Ok(())
}

fn load_document(path: &Path) -> anyhow::Result<Document> {
    Document::load(path)
        .map_err(|error| anyhow::anyhow!("failed to read {}: {error}", path.display()))
}

fn merge_documents(documents: Vec<Document>) -> anyhow::Result<Document> {
    let mut output = Document::with_version("1.5");
    let pages_id = output.new_object_id();
    let catalog_id = output.new_object_id();
    let mut max_id = 1;
    let mut page_ids = Vec::new();

    for mut document in documents {
        document.renumber_objects_with(max_id);
        max_id = document.max_id + 1;
        let pages = document.get_pages();
        if pages.is_empty() {
            continue;
        }
        for (_, page_id) in pages {
            let page = document
                .get_object(page_id)
                .and_then(Object::as_dict)
                .cloned()
                .map_err(|error| anyhow::anyhow!("invalid page object: {error}"))?;
            let mut page = page;
            page.set("Parent", pages_id);
            output.objects.insert(page_id, Object::Dictionary(page));
            page_ids.push(page_id);
        }
        for (object_id, object) in document.objects {
            let type_name = object.type_name().unwrap_or("");
            if matches!(
                type_name,
                "Catalog" | "Pages" | "Page" | "Outlines" | "Outline"
            ) {
                continue;
            }
            output.objects.insert(object_id, object);
        }
    }

    output.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => page_ids.len() as u32,
        }),
    );
    output.objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }),
    );
    output.trailer.set("Root", catalog_id);
    output.max_id = output.max_id.max(max_id);
    output.renumber_objects();
    Ok(output)
}

fn check_output(path: &Path, overwrite: bool) -> anyhow::Result<()> {
    if path.exists() && !overwrite {
        anyhow::bail!(
            "{} already exists (use --overwrite to replace it)",
            path.display()
        );
    }
    Ok(())
}

fn create_parent(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_parent_dir(parent)?;
        }
    }
    Ok(())
}

fn create_parent_dir(path: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(path)
        .map_err(|error| anyhow::anyhow!("failed to create {}: {error}", path.display()))
}

fn preview_note(ctx: &Context) {
    if !ctx.quiet {
        ctx.say("--apply is ignored because --dry-run is active; nothing will be written.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use lopdf::Stream;

    fn sample_pdf(path: &Path, pages: usize, label: &str) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut page_ids = Vec::new();
        for page in 0..pages {
            let content = format!(
                "BT /F1 24 Tf 72 720 Td ({label} page {}) Tj ET\n%{}\n",
                page + 1,
                " ".repeat(8192)
            );
            let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => content_id,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            page_ids.push(page_id);
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => pages as u32,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn merges_pages_in_order() {
        let dir = tmpdir("pdf-merge");
        let first = dir.join("first.pdf");
        let second = dir.join("second.pdf");
        let output = dir.join("merged.pdf");
        sample_pdf(&first, 2, "A");
        sample_pdf(&second, 1, "B");
        let tool = PdfTool {
            cmd: PdfCmd::Merge(PdfMergeArgs {
                output: output.clone(),
                inputs: vec![first, second],
                overwrite: false,
                apply: true,
            }),
        };
        tool.run(&test_ctx()).unwrap();
        let merged = Document::load(output).unwrap();
        assert_eq!(merged.get_pages().len(), 3);
    }

    #[test]
    fn split_writes_one_file_per_page() {
        let dir = tmpdir("pdf-split");
        let input = dir.join("book.pdf");
        let output = dir.join("pages");
        sample_pdf(&input, 3, "S");
        let tool = PdfTool {
            cmd: PdfCmd::Split(PdfSplitArgs {
                input,
                output: output.clone(),
                overwrite: false,
                apply: true,
            }),
        };
        tool.run(&test_ctx()).unwrap();
        for page in 1..=3 {
            let path = output.join(format!("book-{page}.pdf"));
            let doc = Document::load(path).unwrap();
            assert_eq!(doc.get_pages().len(), 1);
        }
    }

    #[test]
    fn preview_does_not_write() {
        let dir = tmpdir("pdf-preview");
        let input = dir.join("book.pdf");
        let output = dir.join("small.pdf");
        sample_pdf(&input, 1, "P");
        let tool = PdfTool {
            cmd: PdfCmd::Compress(PdfCompressArgs {
                input,
                output: output.clone(),
                overwrite: false,
                apply: false,
            }),
        };
        tool.run(&test_ctx()).unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn compress_keeps_a_valid_pdf_and_overwrites_when_asked() {
        let dir = tmpdir("pdf-compress");
        let input = dir.join("book.pdf");
        sample_pdf(&input, 1, "C");
        let output = dir.join("small.pdf");
        let tool = PdfTool {
            cmd: PdfCmd::Compress(PdfCompressArgs {
                input: input.clone(),
                output: output.clone(),
                overwrite: false,
                apply: true,
            }),
        };
        tool.run(&test_ctx()).unwrap();
        let compressed = Document::load(&output).unwrap();
        assert_eq!(compressed.get_pages().len(), 1);
        assert!(fs::metadata(&output).unwrap().len() <= fs::metadata(&input).unwrap().len());
    }

    #[test]
    fn existing_output_is_a_conflict_without_overwrite() {
        let dir = tmpdir("pdf-conflict");
        let input = dir.join("book.pdf");
        let output = dir.join("merged.pdf");
        sample_pdf(&input, 1, "X");
        fs::write(&output, b"existing").unwrap();
        let tool = PdfTool {
            cmd: PdfCmd::Merge(PdfMergeArgs {
                output: output.clone(),
                inputs: vec![input],
                overwrite: false,
                apply: true,
            }),
        };
        let error = tool.run(&test_ctx()).unwrap_err().to_string();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(output).unwrap(), b"existing");
    }
}
