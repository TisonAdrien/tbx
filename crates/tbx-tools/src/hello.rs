use clap::Args;
use tbx_core::{Context, Tool};

#[derive(Args, Debug, Clone)]
pub struct HelloArgs {
    /// Name to greet (defaults to "world")
    pub name: Option<String>,
}

pub struct HelloTool {
    pub args: HelloArgs,
}

impl Tool for HelloTool {
    fn name(&self) -> &'static str {
        "hello"
    }
    fn description(&self) -> &'static str {
        "Demo tool — prints a greeting"
    }
    fn run(&self, ctx: &Context) -> anyhow::Result<()> {
        let name = self.args.name.as_deref().unwrap_or("world");
        ctx.dry().execute("print greeting", || {
            if ctx.json {
                println!("{{\"message\":\"Hello, {name}!\"}}");
            } else {
                println!("Hello, {name}!");
            }
            Ok(())
        })
    }
}
