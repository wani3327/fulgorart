use anyhow::Result;
use clap::{Parser, Subcommand};
use fulgorart_db::{Db, DbConfig};
use fulgorart_storage::{R2Client, R2Config};

mod gallery_dl_tool;
mod import;
mod ingestor;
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
    /// Print the Pixiv download settings used by ingest-pixiv.sh, one per line
    PixivConfig,
    /// Process uploaded tag jobs with the local WD14 tagger
    TaggerTool(tagger_tool::Args),
    /// Import gallery-dl Pixiv JSON and downloaded files into the DB
    GalleryDl(gallery_dl_tool::Args),
    /// Import images from posts you liked on a service (e.g. `ingestor x`)
    Ingestor(ingestor::Args),
    /// Process uploaded tag jobs on the Cloud Run tagger job
    RemoteTagger(remote_tagger_tool::Args),
}

async fn connect_db() -> Result<Db> {
    let db_config = DbConfig::from_env();
    Db::connect(&db_config.path).await
}

async fn connect_r2() -> Result<R2Client> {
    let r2_config = R2Config::from_env();
    R2Client::new(&r2_config).await
}

fn main() -> Result<()> {
    fulgorart_core::config::load()?;
    run_app()
}

#[tokio::main]
async fn run_app() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::PixivConfig => print_pixiv_config()?,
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
        Commands::Ingestor(args) => ingestor::run(args).await?,
        Commands::RemoteTagger(args) => {
            let db = connect_db().await?;
            let job = remote_tagger_tool::CloudRunJob::from_env()?;
            remote_tagger_tool::run(args, &db, &job).await?
        }
    }

    Ok(())
}

// Use a fixed list of fields. Never emit the entire configuration to the shell.
fn print_pixiv_config() -> Result<()> {
    use anyhow::{ensure, Context};
    use std::env;
    let url = env::var("PIXIV_BOOKMARKS_URL").context("Set ingest.pixiv.bookmarks_url")?;
    ensure!(
        url.starts_with("https://") && !url.contains(['\n', '\r']),
        "Invalid Pixiv bookmarks URL"
    );
    let archive = env::var("GDL_ARCHIVE").unwrap_or_else(|_| "pixiv.arc".into());
    ensure!(
        !matches!(archive.as_str(), "" | "." | "..") && !archive.contains(['/', '\n', '\r']),
        "Expected an archive filename inside gdl/state"
    );
    let abort_after = env::var("GDL_ABORT_AFTER")
        .unwrap_or_else(|_| "20".into())
        .parse::<std::num::NonZeroU32>()
        .context("Invalid GDL_ABORT_AFTER")?;
    println!("{url}\n{archive}\n{abort_after}");
    Ok(())
}
