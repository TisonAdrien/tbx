//! Generate alt text and captions with an AI vision model.

use crate::ai::AiOptions;
use crate::img::resize::collect_images;
use crate::img::vision::prepare_image;
use anyhow::{anyhow, bail};
use clap::Args;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tbx_ai_core::{AiClient, ChatRequest};
use tbx_core::{Context, Tool};

/// Generate alt text and a caption for each image.
#[derive(Args, Debug, Clone)]
pub struct ImgAltTextArgs {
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

/// Alt-text tool implementation.
#[derive(Debug, Clone)]
pub struct ImgAltTextTool {
    pub args: ImgAltTextArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AltText {
    alt: String,
    caption: String,
}

impl Tool for ImgAltTextTool {
    fn name(&self) -> &'static str {
        "img alt-text"
    }

    fn description(&self) -> &'static str {
        "Generate alt text and a caption for images using an AI provider"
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
                Ok(result) => {
                    if ctx.json {
                        println!(
                            "{}",
                            json!({
                                "source": path.display().to_string(),
                                "alt": result.alt,
                                "caption": result.caption,
                                "status": "ok",
                            })
                        );
                    } else {
                        ctx.say(&format!("{}", path.display()));
                        ctx.say(&format!("  alt: {}", result.alt));
                        ctx.say(&format!("  caption: {}", result.caption));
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

fn analyze_image(client: &AiClient, path: &Path) -> anyhow::Result<AltText> {
    let image = prepare_image(path)?;
    let request = ChatRequest::text(
        "Write accessibility alt text and a short caption for this image.\n\n\
         Return only valid JSON with exactly two string fields:\n\
         {\"alt\": \"concise description of the image for screen readers\", \
         \"caption\": \"one short sentence describing the image\"}\n\
         No markdown, no code fences, no extra explanation.",
    )
    .with_system("You write accessible image descriptions for websites.")
    .with_image(image)
    .with_json();
    let raw = client.complete(&request)?;
    parse_alt_response(&raw)
}

fn parse_alt_response(raw: &str) -> anyhow::Result<AltText> {
    let trimmed = raw.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| anyhow!("model response did not contain a JSON object"))?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| anyhow!("model response did not contain a JSON object"))?;
    if end < start {
        bail!("model response contained malformed JSON");
    }
    let value: Value = serde_json::from_str(&trimmed[start..=end])
        .map_err(|error| anyhow!("model returned invalid JSON for alt text: {error}"))?;

    let alt = value
        .get("alt")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let caption = value
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if alt.is_empty() {
        bail!("model returned an empty alt text");
    }
    if caption.is_empty() {
        bail!("model returned an empty caption");
    }
    Ok(AltText {
        alt: alt.to_string(),
        caption: caption.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{mock_ollama_sequence, test_client, tmpdir, write_test_image};

    #[test]
    fn parses_alt_response_with_fences() {
        let parsed = parse_alt_response(
            "```json\n{\"alt\":\"A red square\",\"caption\":\"A red square on white\"}\n```",
        )
        .unwrap();
        assert_eq!(parsed.alt, "A red square");
        assert_eq!(parsed.caption, "A red square on white");
        assert!(parse_alt_response("{\"alt\":\"\",\"caption\":\"x\"}").is_err());
        assert!(parse_alt_response("not json").is_err());
    }

    #[test]
    fn analyzes_image_with_ai_provider() {
        let dir = tmpdir("alt-text");
        let source = dir.join("photo.png");
        write_test_image(&source);
        let base_url = mock_ollama_sequence(vec![
            r#"{"alt":"A red square","caption":"A red square on white"}"#.to_string(),
        ]);
        let client = test_client(base_url);

        let result = analyze_image(&client, &source).unwrap();
        assert_eq!(result.alt, "A red square");
        assert_eq!(result.caption, "A red square on white");
    }
}
