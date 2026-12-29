use anyhow::Result;
use clap::Parser;
#[cfg(feature = "import")]
use fulgorart_engine::ImportCommand;
use fulgorart_engine::{Cli, Commands};

fn main() -> Result<std::process::ExitCode> {
    fulgorart_core::config::load()?;
    let cli = Cli::parse();
    let worker = match &cli.command {
        #[cfg(all(feature = "sqlite", feature = "import"))]
        Commands::Audit(_) => "audit",
        #[cfg(feature = "import")]
        Commands::Import(_) => "import",
        #[cfg(feature = "tag")]
        Commands::Tag(_) => "tag",
    };
    fulgorart_core::logging::init(worker)?;
    let command = match &cli.command {
        #[cfg(all(feature = "sqlite", feature = "import"))]
        Commands::Audit(_) => "audit",
        #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
        Commands::Import(ImportCommand::GalleryDl(_)) => "import gallery-dl",
        #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
        Commands::Import(ImportCommand::Local(_)) => "import local",
        #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
        Commands::Import(ImportCommand::Ingestor(_)) => "import ingestor",
        #[cfg(feature = "tag")]
        Commands::Tag(_) => "tag",
    };
    tracing::info!(target: "progress", command, "CLI started");
    run_app(cli).inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app(cli: Cli) -> Result<std::process::ExitCode> {
    fulgorart_engine::run(cli.command).await
}
