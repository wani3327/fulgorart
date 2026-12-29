use anyhow::Result;
use clap::Parser;
use fulgorart_engine::{Cli, Commands};
fn main() -> Result<()> {
    fulgorart_core::config::load()?;
    let cli = Cli::parse();
    let worker = match &cli.command {
        #[cfg(feature = "import")]
        Commands::Import(_) => "import",
        #[cfg(feature = "tag")]
        Commands::Tag(_) => "tag",
    };
    fulgorart_core::logging::init(worker)?;
    run_app(cli).inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app(cli: Cli) -> Result<()> {
    fulgorart_engine::run(cli.command).await
}
