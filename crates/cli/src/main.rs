use anyhow::Result;
use clap::{Parser, Subcommand};
use fulgorart_db::Db;
use fulgorart_storage::{R2Client, R2Config};

// Keep CLI output usable by scripts even when the file filter suppresses it.
macro_rules! report {
    ($($arg:tt)*) => {{
        let message = format!($($arg)*);
        println!("{message}");
        tracing::info!(target: "progress", "{message}");
    }};
}

macro_rules! report_error {
    ($($arg:tt)*) => {{
        let message = format!($($arg)*);
        eprintln!("{message}");
        tracing::error!(target: "progress", "{message}");
    }};
}

mod gallery_dl_tool;
mod import;
mod ingestor;
mod local;
mod remote_tagger_tool;
mod tagger_tool;

#[derive(Parser)]
#[command(name = "fulgorart-cli", about = "FulgorArt command-line tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Record downloader output from the Compose pipeline.
    #[command(hide = true)]
    WorkerLog,
    /// Process uploaded tag jobs with the local WD14 tagger
    TaggerTool(tagger_tool::Args),
    /// Import gallery-dl Pixiv JSON and downloaded files into the DB
    GalleryDl(gallery_dl_tool::Args),
    /// Import local images or videos without gallery-dl metadata
    Local(local::Args),
    /// Import images from posts you liked on a service (e.g. `ingestor x`)
    Ingestor(ingestor::Args),
    /// Process uploaded tag jobs on the Cloud Run tagger job
    RemoteTagger(remote_tagger_tool::Args),
}

async fn connect_db() -> Result<Db> {
    Db::connect(&fulgorart_core::config::get().database_path()).await
}

async fn connect_r2() -> Result<R2Client> {
    let r2_config = R2Config::from_config(&fulgorart_core::config::get().storage);
    R2Client::new(&r2_config).await
}

fn main() -> Result<()> {
    fulgorart_core::config::load()?;
    let cli = Cli::parse();
    let worker = match &cli.command {
        Commands::WorkerLog => "gallery-dl",
        Commands::Local(_) => "local",
        Commands::GalleryDl(_) => "import",
        Commands::TaggerTool(_) => "tagger",
        Commands::RemoteTagger(_) => "remote-tagger",
        Commands::Ingestor(_) => "ingestor",
    };
    fulgorart_core::logging::init(worker)?;
    run_app(cli).inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::WorkerLog => {
            for line in std::io::stdin().lines() {
                report!("{}", line?);
            }
        }
        Commands::TaggerTool(args) => {
            let db = connect_db().await?;
            let r2 = connect_r2().await?;
            tagger_tool::run(args, &db, &r2).await?;
        }
        Commands::GalleryDl(args) => {
            let db = connect_db().await?;
            let r2 = connect_r2().await?;
            gallery_dl_tool::run(args, &db, &r2).await?;
        }
        Commands::Local(args) => local::run(args).await?,
        Commands::Ingestor(args) => ingestor::run(args).await?,
        Commands::RemoteTagger(args) => {
            let db = connect_db().await?;
            let job = remote_tagger_tool::CloudRunJob::from_config(
                &fulgorart_core::config::get().tagger.cloud_run,
            )?;
            remote_tagger_tool::run(args, &db, &job).await?
        }
    }

    Ok(())
}
