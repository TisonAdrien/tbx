use crate::Context;

/// Contract implemented by every `tbx` tool.
pub trait Tool {
    /// Short name (used in help output).
    fn name(&self) -> &'static str;

    /// One-line description.
    fn description(&self) -> &'static str;

    /// Run the tool with the given context.
    fn run(&self, ctx: &Context) -> anyhow::Result<()>;
}
