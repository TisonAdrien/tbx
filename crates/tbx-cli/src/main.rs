use std::io::Write;

use anyhow::Context as _;
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{generate, Shell};
use clap_mangen::Man;
use tbx_core::{Context, Tool};
use tbx_tools::ai_check::{AiCheckArgs, AiCheckTool};
use tbx_tools::ai_extract::{AiExtractArgs, AiExtractTool};
use tbx_tools::ai_prompt::{AiChatArgs, AiChatTool, AiPromptArgs, AiPromptTool};
use tbx_tools::archive::{ArchiveCmd, ArchiveTool};
use tbx_tools::audio::{AudioCmd, AudioTool};
use tbx_tools::batch::{BatchCmd, BatchTool};
use tbx_tools::checksum::{ChecksumCmd, ChecksumTool};
use tbx_tools::convert::{ConvertArgs, ConvertTool};
use tbx_tools::data::{DataCmd, DataTool};
use tbx_tools::dedupe::{DedupeArgs, DedupeTool};
use tbx_tools::doc::{DocCmd, DocTool};
use tbx_tools::doctor::{DoctorArgs, DoctorTool};
use tbx_tools::download::{DownloadArgs, DownloadTool};
use tbx_tools::einvoice::{EinvoiceCmd, EinvoiceTool};
use tbx_tools::hash::{HashArgs, HashTool};
use tbx_tools::hello::{HelloArgs, HelloTool};
use tbx_tools::img::optimize::ImgOptimizeTool;
use tbx_tools::img::resize::ImgResizeTool;
use tbx_tools::img::ImgCmd;
use tbx_tools::media::{MediaCmd, MediaTool};
use tbx_tools::meeting::{MeetingArgs, MeetingTool};
use tbx_tools::ocr::{OcrArgs, OcrTool};
use tbx_tools::pdf::{PdfCmd, PdfTool};
use tbx_tools::pdf_extra::{ImgToPdfArgs, ImgToPdfTool};
use tbx_tools::rename::{RenameArgs, RenameTool};
use tbx_tools::search::{SearchCmd, SearchTool};
use tbx_tools::serve::{ServeArgs, ServeTool};
use tbx_tools::web::{WebCmd, WebTool};

// tbx-new-tool:imports

mod mcp;
mod schema;

#[derive(Parser, Debug)]
#[command(
    name = "tbx",
    version,
    about = "Boîte à outils pour tâches répétitives",
    long_about = None
)]
struct Cli {
    /// Show what would be done without executing anything
    #[arg(long, global = true)]
    dry_run: bool,

    /// Suppress non-error output
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Verbose output (to stderr)
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Output machine-readable JSON (JSONL)
    #[arg(long, global = true)]
    json: bool,

    /// Continue on first error when supported by the tool
    #[arg(long, global = true)]
    continue_on_error: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// AI provider tools (prompt, chat, check, structured extraction)
    #[command(subcommand)]
    Ai(AiCmd),
    /// Convert documents (PDF, Office, HTML, EPUB, e-mail) to Markdown + JSON
    #[command(subcommand)]
    Doc(DocCmd),
    /// Create, verify and audit integrity manifests
    #[command(subcommand)]
    Checksum(ChecksumCmd),
    /// Diagnose binaries, environment, AI providers and local indexes
    Doctor(DoctorArgs),
    /// Demo tool — prints a greeting
    Hello(HelloArgs),
    /// Compute file hashes (blake3)
    Hash(HashArgs),
    /// Bulk rename files using regex, templates, and auto-numbering
    #[command(
        long_about = "Bulk rename files using regex, templates, and auto-numbering.\n\n\
        Examples:\n  \
        tbx rename --replace 'photo-$0' *.jpg          # add prefix\n  \
        tbx rename --regex 'IMG_(\\d+)' --replace 'photo-$1' *.jpg\n  \
        tbx rename --replace 'photo-{num}' --number *.jpg\n  \
        tbx rename --replace 'x-$0' --apply *.jpg      # actually rename\n\n\
        Safe by default: without --apply, only a preview is printed.\n\
        Use --json for machine-readable JSONL output.\n\
        Use --full to match/replace the full filename (extension included)."
    )]
    Rename(RenameArgs),
    /// Find duplicate files by content hash (blake3)
    #[command(long_about = "Find duplicate files by content hash (blake3).\n\n\
        Examples:\n  \
        tbx dedupe downloads/                             # preview duplicates\n  \
        tbx dedupe -r --min-size 1M photos/               # recursive, >= 1 MiB\n  \
        tbx dedupe --ext jpg,png -r photos/               # extension filter\n  \
        tbx dedupe --move-to ./dupes --apply photos/      # move duplicates\n  \
        tbx dedupe --delete --yes --apply photos/         # delete duplicates\n  \
        tbx dedupe --json photos/                         # JSONL output\n\n\
        Safe by default: actions only happen with --apply, and --delete \
        additionally requires --yes. The global --dry-run flag always wins.\n\
        --json emits one JSON object per duplicate group \
        ({\"hash\",\"size\",\"files\"}).")]
    Dedupe(DedupeArgs),
    /// Convert between JSON, YAML, CSV, and TOML
    #[command(long_about = "Convert between JSON, YAML, CSV, and TOML.\n\n\
        Examples:\n  \
        tbx convert data.json --to yaml                    # print YAML to stdout\n  \
        tbx convert data.json -o data.toml --apply         # write TOML\n  \
        tbx convert data.yaml --to json                    # detect input from extension\n  \
        cat data.json | tbx convert --from json --to yaml  # read stdin\n  \
        tbx convert data.json -o data.toml                 # preview only\n\n\
        Safe by default: with --output, files are only written with --apply. \
        The global --dry-run flag always wins.\n\
        Use --to json without global --json to emit JSON data; global --json \
        emits a JSONL report line.")]
    Convert(ConvertArgs),
    /// Extract visible text from images using an AI provider
    #[command(
        long_about = "Extract visible text from images using an AI vision provider.\n\n\
        Examples:\n  \
        tbx ocr scan.png                                      # print extracted text\n  \
        tbx ocr -r scans/                                     # recursive\n  \
        tbx ocr --model llava --json scan.png                 # JSONL output\n  \
        tbx ocr --provider openai --base-url http://localhost:8000/v1 scan.png\n\n\
        This tool is read-only: it never modifies or creates files.\n\
        --json emits one JSON object per image: \
        {\"source\",\"text\",\"status\"} or {\"source\",\"status\":\"error\",\"error\"}."
    )]
    Ocr(OcrArgs),
    /// Image tools
    #[command(subcommand)]
    Img(ImgCmd),
    /// Audio tools
    #[command(subcommand)]
    Audio(AudioCmd),
    /// Semantic search over local text files
    #[command(subcommand)]
    Search(SearchCmd),
    /// Serve a directory over local HTTP
    Serve(ServeArgs),
    /// Generate shell completions
    Completions(CompletionsArgs),
    /// Generate a man page
    Man(ManArgs),
    /// PDF tools
    #[command(subcommand)]
    Pdf(PdfCmd),
    /// Combine images into a PDF
    ImgToPdf(ImgToPdfArgs),
    /// Query, diff and validate structured data (JSON, JSONL, CSV)
    #[command(subcommand)]
    Data(DataCmd),
    /// Validate and export e-invoices (XRechnung, Peppol, Factur-X)
    #[command(subcommand)]
    Einvoice(EinvoiceCmd),
    /// Safe archive extraction, creation, listing and verification
    #[command(subcommand)]
    Archive(ArchiveCmd),
    /// Run a resumable batch of tbx jobs with checkpoints
    #[command(subcommand)]
    Batch(BatchCmd),
    /// Transcribe a meeting and produce summary, chapters, actions and SRT
    Meeting(MeetingArgs),
    /// Fetch media with yt-dlp
    #[command(subcommand)]
    Media(MediaCmd),
    /// Web utilities (screenshot, link checking)
    #[command(subcommand)]
    Web(WebCmd),
    /// Download files with parallel workers and resume support
    #[command(
        long_about = "Download files with parallel workers and HTTP Range resume.\n\n\
        Examples:\n  \
        tbx download https://example.com/a.zip -o downloads/        # download\n  \
        tbx download -j 8 url1 url2 -o downloads/                   # parallel\n  \
        tbx download --dry-run url1                                 # preview only\n  \
        tbx download --overwrite url1                                # restart from zero\n\n\
        Existing files are resumed from their current size with a Range request. \
        Without --overwrite, a server that returns 200 restarts the file. \
        The global --dry-run flag prevents network access and file writes.\n\
        --json emits one object per URL: \
        {\"url\",\"path\",\"bytes\",\"status\"}."
    )]
    Download(DownloadArgs),
    /// Print a machine-readable manifest of all commands and arguments
    Schema,
    /// Model Context Protocol tools for agents
    #[command(subcommand)]
    Mcp(mcp::McpCmd),
    // tbx-new-tool:variants
}

#[derive(Subcommand, Debug)]
enum AiCmd {
    /// Send a prompt with files, templates, JSON schema and cache
    Prompt(AiPromptArgs),
    /// Interactive or piped multi-turn chat with local session history
    Chat(AiChatArgs),
    /// Check provider reachability, models and capabilities
    Check(AiCheckArgs),
    /// Extract structured data with field evidence and deterministic checks
    Extract(AiExtractArgs),
}

#[derive(clap::Args, Debug)]
struct CompletionsArgs {
    /// Shell to generate completions for
    #[arg(value_enum)]
    shell: Shell,
}

#[derive(clap::Args, Debug)]
struct ManArgs {
    /// Command path (for example: img resize). Omit for the top-level tbx page.
    #[arg(value_name = "COMMAND")]
    command: Vec<String>,
}

fn resolve_command(path: &[String]) -> anyhow::Result<clap::Command> {
    let mut command = Cli::command();
    for name in path {
        let next = command
            .get_subcommands()
            .find(|sub| sub.get_name() == name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown command: {name}"))?;
        command = next;
    }
    if !path.is_empty() {
        let man_name: &'static str = Box::leak(format!("tbx-{}", path.join("-")).into_boxed_str());
        command = command.name(man_name).bin_name(man_name);
    }
    Ok(command)
}

fn render_man(path: &[String], out: &mut dyn Write) -> anyhow::Result<()> {
    let command = resolve_command(path)?;
    Man::new(command)
        .render(out)
        .context("failed to render man page")
}

fn render_completions(shell: Shell, out: &mut dyn Write) {
    generate(shell, &mut Cli::command(), "tbx", out);
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let ctx = Context {
        dry_run: cli.dry_run,
        quiet: cli.quiet,
        verbose: cli.verbose,
        json: cli.json,
        continue_on_error: cli.continue_on_error,
    };

    match cli.cmd {
        Cmd::Ai(cmd) => match cmd {
            AiCmd::Prompt(args) => AiPromptTool { args }.run(&ctx),
            AiCmd::Chat(args) => AiChatTool { args }.run(&ctx),
            AiCmd::Check(args) => AiCheckTool { args }.run(&ctx),
            AiCmd::Extract(args) => AiExtractTool { args }.run(&ctx),
        },
        Cmd::Doc(cmd) => DocTool { cmd }.run(&ctx),
        Cmd::Checksum(cmd) => ChecksumTool { cmd }.run(&ctx),
        Cmd::Doctor(args) => DoctorTool { args }.run(&ctx),
        Cmd::Hello(args) => HelloTool { args }.run(&ctx),
        Cmd::Hash(args) => HashTool { args }.run(&ctx),
        Cmd::Rename(args) => RenameTool { args }.run(&ctx),
        Cmd::Dedupe(args) => DedupeTool { args }.run(&ctx),
        Cmd::Convert(args) => ConvertTool { args }.run(&ctx),
        Cmd::Ocr(args) => OcrTool { args }.run(&ctx),
        Cmd::Img(cmd) => match cmd {
            ImgCmd::Resize(args) => ImgResizeTool { args }.run(&ctx),
            ImgCmd::RenameAi(args) => tbx_tools::img::rename_ai::ImgRenameAiTool { args }.run(&ctx),
            ImgCmd::AltText(args) => tbx_tools::img::alt_text::ImgAltTextTool { args }.run(&ctx),
            ImgCmd::Optimize(args) => ImgOptimizeTool { args }.run(&ctx),
            ImgCmd::Similar(args) => tbx_tools::img::similar::ImgSimilarTool { args }.run(&ctx),
        },
        Cmd::Completions(args) => {
            let mut out = std::io::stdout().lock();
            render_completions(args.shell, &mut out);
            Ok(())
        }
        Cmd::Man(args) => {
            let mut out = std::io::stdout().lock();
            render_man(&args.command, &mut out)
        }
        Cmd::Download(args) => DownloadTool { args }.run(&ctx),
        Cmd::Search(cmd) => SearchTool { cmd }.run(&ctx),
        Cmd::Serve(args) => ServeTool { args }.run(&ctx),
        Cmd::Pdf(cmd) => PdfTool { cmd }.run(&ctx),
        Cmd::ImgToPdf(args) => ImgToPdfTool { args }.run(&ctx),
        Cmd::Data(cmd) => DataTool { cmd }.run(&ctx),
        Cmd::Einvoice(cmd) => EinvoiceTool { cmd }.run(&ctx),
        Cmd::Archive(cmd) => ArchiveTool { cmd }.run(&ctx),
        Cmd::Batch(cmd) => BatchTool { cmd }.run(&ctx),
        Cmd::Meeting(args) => MeetingTool { args }.run(&ctx),
        Cmd::Media(cmd) => MediaTool { cmd }.run(&ctx),
        Cmd::Web(cmd) => WebTool { cmd }.run(&ctx),
        Cmd::Audio(cmd) => AudioTool { cmd }.run(&ctx),
        // tbx-new-tool:dispatch
        Cmd::Schema => {
            let value = schema::manifest(&Cli::command());
            if ctx.json {
                println!("{value}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value)
                        .context("failed to render schema manifest")?
                );
            }
            Ok(())
        }
        Cmd::Mcp(cmd) => match cmd {
            mcp::McpCmd::Serve(args) => {
                let catalog = schema::catalog(&Cli::command());
                mcp::serve(&args, &ctx, &catalog)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completions_are_generated_for_bash() {
        let mut out = Vec::new();
        render_completions(Shell::Bash, &mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("_tbx"));
        assert!(text.contains("completions"));
    }

    #[test]
    fn man_page_is_generated_for_top_level() {
        let mut out = Vec::new();
        render_man(&[], &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(".TH tbx"));
        assert!(text.contains("tbx"));
    }

    #[test]
    fn man_page_supports_nested_commands() {
        let path = vec!["img".to_string(), "resize".to_string()];
        let mut out = Vec::new();
        render_man(&path, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(".TH tbx-img-resize"));
    }

    #[test]
    fn man_page_rejects_unknown_command() {
        let path = vec!["does-not-exist".to_string()];
        let mut out = Vec::new();
        let err = render_man(&path, &mut out).unwrap_err();
        assert!(format!("{err:#}").contains("unknown command"));
    }
}
