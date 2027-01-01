use clap::{Parser, Subcommand};
use tbx_core::{Context, Tool};
use tbx_tools::hash::{HashArgs, HashTool};
use tbx_tools::hello::{HelloArgs, HelloTool};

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

    /// Output machine-readable JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Demo tool — prints a greeting
    Hello(HelloArgs),
    /// Compute file hashes (blake3)
    Hash(HashArgs),
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let ctx = Context {
        dry_run: cli.dry_run,
        quiet: cli.quiet,
        verbose: cli.verbose,
        json: cli.json,
    };

    match cli.cmd {
        Cmd::Hello(args) => HelloTool { args }.run(&ctx),
        Cmd::Hash(args) => HashTool { args }.run(&ctx),
    }
}
