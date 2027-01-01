//! Extract text from images with an AI vision model.

use crate::ai::AiOptions;
use crate::img::resize::collect_images;
use crate::img::vision::prepare_image;
use anyhow::bail;
use clap::Args;
use serde_json::json;
use std::path::{Path, PathBuf};
use tbx_ai_core::{AiClient, ChatRequest};
use tbx_core::{Context, Tool};

/// Extract visible text from images.
#[derive(Args, Debug, Clone)]
pub struct OcrArgs {
    /// Recurse into directories.
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Only process these extensions (comma-separated, case-insensitive).
    #[arg(long, value_delimiter = ',', value_name = "LIST")]
    pub ext: Vec<String>,

    #[command(flatten)]
    pub ai: AiOptions,

    /// Files or directories to process.
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,
}

/// OCR tool implementation.
#[derive(Debug, Clone)]
pub struct OcrTool {
    pub args: OcrArgs,
}

impl Tool for OcrTool {
    fn name(&self) -> &'static str {
        "ocr"
    }

    fn description(&self) -> &'static str {
        "Extract visible text from images using an AI provider"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        let files = collect_images(&self.args.paths, self.args.recursive, &self.args.ext)?;
        if files.is_empty() {
            if !ctx.json {
                ctx.say("No images matched.");
            }
            return Ok(());
        }

        let client = self.args.ai.client()?;
        let progress =
            (files.len() > 1 && !ctx.quiet).then(|| tbx_core::progress_bar(files.len() as u64));

        for path in &files {
            match analyze_image(&client, path) {
                Ok(text) => {
                    if ctx.json {
                        println!(
                            "{}",
                            json!({
                                "source": path.display().to_string(),
                                "text": text,
                                "status": "ok",
                            })
                        );
                    } else {
                        ctx.say(&format!("{}", path.display()));
                        if text.is_empty() {
                            ctx.say("(no text)");
                        } else {
                            ctx.say(&text);
                        }
                    }
                }
                Err(error) => {
                    if ctx.json {
                        println!(
                            "{}",
                            json!({
                                "source": path.display().to_string(),
                                "status": "error",
                                "error": error.to_string(),
                            })
                        );
                    } else {
                        ctx.say(&format!("error: {}: {error}", path.display()));
                    }
                    if !ctx.continue_on_error_flag() {
                        if let Some(progress) = &progress {
                            progress.finish_and_clear();
                        }
                        bail!("aborted after error on {}", path.display());
                    }
                }
            }
            if let Some(progress) = &progress {
                progress.inc(1);
            }
        }
        if let Some(progress) = progress {
            progress.finish_and_clear();
        }
        Ok(())
    }
}

fn analyze_image(client: &AiClient, path: &Path) -> anyhow::Result<String> {
    let image = prepare_image(path)?;
    let request = ChatRequest::text(
        "Extract all visible text from the image exactly as written.\n\n\
         Preserve line breaks and reading order. Return only the transcribed \
         text, with no commentary or markdown. If there is no text, return an \
         empty string.",
    )
    .with_system("You are an OCR engine.")
    .with_image(image);
    let raw = client.complete(&request)?;
    Ok(clean_ocr_text(&raw))
}

fn clean_ocr_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("```") && trimmed.ends_with("```") && trimmed.matches("```").count() >= 2
    {
        let inner = &trimmed[3..trimmed.len() - 3];
        let inner = inner
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric())
            .trim_start_matches(['\r', '\n']);
        return inner.trim().to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{mock_ollama_sequence, test_client, tmpdir, write_test_image};

    #[test]
    fn cleans_ocr_text_and_code_fences() {
        assert_eq!(clean_ocr_text("```text\nHello\nWorld\n```"), "Hello\nWorld");
        assert_eq!(clean_ocr_text("  Hello  \n"), "Hello");
    }

    #[test]
    fn extracts_text_with_ai_provider() {
        let dir = tmpdir("ocr");
        let source = dir.join("scan.png");
        write_test_image(&source);
        let base_url = mock_ollama_sequence(vec!["Hello\nWorld".to_string()]);
        let client = test_client(base_url);

        let text = analyze_image(&client, &source).unwrap();
        assert_eq!(text, "Hello\nWorld");
    }
}
