/// Guard that executes an action only when `dry_run` is disabled.
#[derive(Debug, Clone, Copy)]
pub struct DryRun {
    pub enabled: bool,
}

impl DryRun {
    /// Execute `f` if not in dry-run mode, otherwise print the description.
    pub fn execute<F>(&self, description: &str, f: F) -> anyhow::Result<()>
    where
        F: FnOnce() -> anyhow::Result<()>,
    {
        if self.enabled {
            println!("[dry-run] {description}");
            Ok(())
        } else {
            f()
        }
    }
}
