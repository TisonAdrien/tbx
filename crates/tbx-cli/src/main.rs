use clap::{Parser, Subcommand};
use tbx_core::{Context, Tool};
use tbx_tools::convert::{ConvertArgs, ConvertTool};
use tbx_tools::dedupe::{DedupeArgs, DedupeTool};
use tbx_tools::hash::{HashArgs, HashTool};
use tbx_tools::hello::{HelloArgs, HelloTool};
use tbx_tools::img::resize::ImgResizeTool;
use tbx_tools::img::ImgCmd;
use tbx_tools::ocr::{OcrArgs, OcrTool};
use tbx_tools::rename::{RenameArgs, RenameTool};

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
        },
    }
}
