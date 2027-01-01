use crate::dry_run::DryRun;

/// Runtime context passed to every tool.
#[derive(Debug, Clone)]
pub struct Context {
    pub dry_run: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub json: bool,
}

impl Context {
    /// Convenience accessor returning a `DryRun` helper bound to this context.
    pub fn dry(&self) -> DryRun {
        DryRun { enabled: self.dry_run }
    }

    /// Print a normal message (suppressed by `--quiet`).
    pub fn say(&self, msg: &str) {
        if !self.quiet {
            println!("{msg}");
        }
    }

    /// Print a diagnostic message (only shown with `--verbose`).
    pub fn detail(&self, msg: &str) {
        if self.verbose {
            eprintln!("{msg}");
        }
    }
}
