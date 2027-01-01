//! Rename images from AI-generated SEO slugs.

use crate::ai::AiOptions;
use crate::img::resize::collect_images;
use crate::img::vision::prepare_image;
use crate::rename::{apply_two_phase, emit_report, validate_targets, RenameOp, RenameStatus};
use clap::Args;
use std::path::{Path, PathBuf};
use tbx_ai_core::{AiClient, ChatRequest};
use tbx_core::{Context, Tool};
use unicode_normalization::UnicodeNormalization;

/// Rename images from AI-generated SEO slugs.
#[derive(Args, Debug, Clone)]
pub struct ImgRenameAiArgs {
    /// Recurse into directories.
    #[arg(short = 'r', long)]
    pub recursive: bool,

    /// Only process these extensions (comma-separated, case-insensitive).
    #[arg(long, value_delimiter = ',', value_name = "LIST")]
    pub ext: Vec<String>,

    /// Maximum number of words in the generated slug.
    #[arg(long, default_value_t = 6, value_name = "N")]
    pub max_words: usize,

    /// Maximum number of characters in the generated slug.
    #[arg(long, default_value_t = 80, value_name = "N")]
    pub max_length: usize,

    /// Actually perform renames (without this: preview only).
    #[arg(long)]
    pub apply: bool,

    /// Allow overwriting existing target files.
    #[arg(long)]
    pub overwrite: bool,

    #[command(flatten)]
    pub ai: AiOptions,

    /// Files or directories to process.
    #[arg(required = true, value_name = "PATHS")]
    pub paths: Vec<PathBuf>,
}

/// Rename tool implementation.
#[derive(Debug, Clone)]
pub struct ImgRenameAiTool {
    pub args: ImgRenameAiArgs,
}

impl Tool for ImgRenameAiTool {
    fn name(&self) -> &'static str {
        "img rename-ai"
    }

    fn description(&self) -> &'static str {
        "Rename images to SEO-friendly slugs based on their content"
    }

    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        if self.args.max_words == 0 {
            anyhow::bail!("--max-words must be greater than 0");
        }
        if self.args.max_length == 0 {
            anyhow::bail!("--max-length must be greater than 0");
        }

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

        let mut plan = Vec::with_capacity(files.len());
        for path in files {
            let op = match analyze_slug(&client, &path, self.args.max_words, self.args.max_length) {
                Ok(slug) => {
                    let target = target_path(&path, &slug);
                    let status = if target == path {
                        RenameStatus::NoOp
                    } else {
                        RenameStatus::Planned
                    };
                    RenameOp {
                        source: path,
                        target,
                        status,
                        message: None,
                    }
                }
                Err(error) => RenameOp {
                    target: path.clone(),
                    source: path,
                    status: RenameStatus::Error,
                    message: Some(error.to_string()),
                },
            };
            plan.push(op);
            if let Some(progress) = &progress {
                progress.inc(1);
            }
        }
        if let Some(progress) = progress {
            progress.finish_and_clear();
        }

        validate_targets(&mut plan, self.args.overwrite);

        let conflicts = plan
            .iter()
            .filter(|op| op.status == RenameStatus::Conflict)
            .count();
        let errors = plan
            .iter()
            .filter(|op| op.status == RenameStatus::Error)
            .count();
        let should_apply = self.args.apply && !ctx.dry_run;

        if !should_apply {
            emit_report(ctx, &plan, true);
            if errors > 0 && !ctx.continue_on_error_flag() {
                anyhow::bail!(
                    "aborted: {} image(s) could not be analyzed (use --continue-on-error to continue)",
                    errors
                );
            }
            return Ok(());
        }

        if (conflicts > 0 || errors > 0) && !ctx.continue_on_error_flag() {
            emit_report(ctx, &plan, true);
            anyhow::bail!(
                "aborted: {} conflict(s), {} error(s); fix or use --continue-on-error",
                conflicts,
                errors
            );
        }

        apply_two_phase(ctx, &mut plan);
        emit_report(ctx, &plan, false);
        Ok(())
    }
}

fn analyze_slug(
    client: &AiClient,
    path: &Path,
    max_words: usize,
    max_length: usize,
) -> anyhow::Result<String> {
    let image = prepare_image(path)?;
    let prompt = format!(
        "Write a concise, descriptive SEO filename slug for this image.\n\n\
         Rules:\n\
         - lowercase ASCII letters, digits and hyphens only\n\
         - 2 to {max_words} words, at most {max_length} characters\n\
         - describe the main subject; avoid generic words like image, photo, picture\n\
         - no file extension, no punctuation, no quotes, no explanation\n\
         Return only the slug."
    );
    let request = ChatRequest::text(prompt)
        .with_system("You write concise SEO filenames for images.")
        .with_image(image);
    let raw = client.complete(&request)?;
    let slug = slugify(&raw, max_words, max_length);
    if slug.is_empty() {
        anyhow::bail!("model returned an empty slug");
    }
    Ok(slug)
}

fn target_path(source: &Path, slug: &str) -> PathBuf {
    let name = match source.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => format!("{slug}.{ext}"),
        None => slug.to_string(),
    };
    let mut target = source.to_path_buf();
    target.set_file_name(name);
    target
}

fn slugify(raw: &str, max_words: usize, max_length: usize) -> String {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned =
        strip_image_extension(line.trim_matches(|c| matches!(c, '"' | '\'' | '`' | ' ' | '\t')));
    let normalized: String = cleaned.nfkd().collect::<String>().to_lowercase();

    let mut slug = String::new();
    let mut pending_dash = false;
    for ch in normalized.chars() {
        if ch.is_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(ch);
        } else {
            pending_dash = true;
        }
    }

    let words: Vec<&str> = slug
        .split('-')
        .filter(|word| !word.is_empty())
        .take(max_words)
        .collect();
    let mut result = words.join("-");
    if result.chars().count() > max_length {
        result = result.chars().take(max_length).collect();
        result = result.trim_end_matches('-').to_string();
    }
    result
}

fn strip_image_extension(value: &str) -> &str {
    let lower = value.to_ascii_lowercase();
    for suffix in [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".tif", ".tiff", ".ico",
    ] {
        if lower.ends_with(suffix) {
            return &value[..value.len() - suffix.len()];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ProviderArg;
    use crate::test_support::{mock_ollama_sequence, test_ctx, tmpdir, write_test_image};

    #[test]
    fn slugify_normalizes_accents_and_punctuation() {
        assert_eq!(slugify("Café & Soleil!!", 6, 80), "cafe-soleil");
        assert_eq!(slugify("\"sunset-beach.png\"", 6, 80), "sunset-beach");
    }

    #[test]
    fn slugify_limits_words_and_length() {
        assert_eq!(slugify("one two three four", 2, 80), "one-two");
        assert_eq!(slugify("abcdefghij", 6, 5), "abcde");
    }

    #[test]
    fn renames_with_ai_slug() {
        let dir = tmpdir("rename-ai");
        let source = dir.join("original.png");
        write_test_image(&source);
        let base_url = mock_ollama_sequence(vec!["sunset-beach".to_string()]);

        ImgRenameAiTool {
            args: ImgRenameAiArgs {
                recursive: false,
                ext: Vec::new(),
                max_words: 6,
                max_length: 80,
                apply: true,
                overwrite: false,
                ai: AiOptions {
                    provider: ProviderArg::Ollama,
                    model: Some("test-model".to_string()),
                    base_url: Some(base_url),
                    timeout: 5,
                    local_only: false,
                    temperature: None,
                    max_tokens: None,
                },
                paths: vec![source.clone()],
            },
        }
        .run(&test_ctx())
        .unwrap();

        assert!(!source.exists());
        assert!(dir.join("sunset-beach.png").exists());
    }
}
