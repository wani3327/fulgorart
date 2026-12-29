#[cfg(not(any(feature = "import", feature = "tag")))]
compile_error!("Enable at least one CLI feature: import or tag");
#[cfg(all(feature = "import", not(any(feature = "sqlite", feature = "remote"))))]
compile_error!("The import feature requires a repository backend: sqlite or remote");

use anyhow::Result;
use clap::{Parser, Subcommand};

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

#[cfg(all(feature = "sqlite", feature = "import"))]
mod audit;
#[cfg(any(feature = "sqlite", feature = "remote"))]
mod backend;
#[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
mod gallery_dl_tool;
#[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
mod import;
#[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
mod ingestor;
#[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
mod local;
#[cfg(feature = "remote")]
mod remote;
#[cfg(feature = "tag")]
mod tagger_tool;

#[derive(Parser)]
#[command(name = "fulgorart-cli", about = "FulgorArt command-line tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Verify active SQLite assets against R2
    #[cfg(all(feature = "sqlite", feature = "import"))]
    Audit(audit::Args),
    /// Import media into the gallery
    #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
    #[command(subcommand)]
    Import(ImportCommand),
    #[cfg(feature = "tag")]
    #[cfg_attr(
        any(feature = "sqlite", feature = "remote"),
        command(about = "Process queued images or predict tags for explicit inputs")
    )]
    #[cfg_attr(
        not(any(feature = "sqlite", feature = "remote")),
        command(about = "Predict tags for explicit inputs")
    )]
    Tag(TagArgs),
}

#[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
#[derive(Subcommand)]
enum ImportCommand {
    /// Import gallery-dl metadata and downloaded files
    GalleryDl(gallery_dl_tool::Args),
    /// Import local images or videos without gallery-dl metadata
    Local(local::Args),
    /// Import images from posts you liked on a service
    Ingestor(ingestor::Args),
}

#[cfg(feature = "tag")]
#[derive(clap::Args)]
pub struct TagArgs {
    /// Predict only and print JSON Lines. Repeat for multiple files, URLs or r2:// keys
    #[arg(long, required = !cfg!(any(feature = "sqlite", feature = "remote")), value_parser = clap::builder::NonEmptyStringValueParser::new())]
    pub input: Vec<String>,

    /// Images to claim per batch
    #[cfg(any(feature = "sqlite", feature = "remote"))]
    #[arg(long, conflicts_with = "input", default_value_t = batch_default(),
          default_value_if("input", clap::builder::ArgPredicate::IsPresent, "20"),
          value_parser = clap::value_parser!(u32).range(1..=i64::from(fulgorart_core::repository::MAX_BATCH)))]
    pub batch_size: u32,

    /// Stop after this many batches (default is to drain the queue)
    #[cfg(any(feature = "sqlite", feature = "remote"))]
    #[arg(long, conflicts_with = "input", value_parser = clap::value_parser!(u32).range(1..))]
    pub max_batches: Option<u32>,
}

// clap considers environment arguments explicit for conflicts. Treat the
// configured batch size as a default so it cannot conflict with --input.
#[cfg(all(feature = "tag", any(feature = "sqlite", feature = "remote")))]
fn batch_default() -> u32 {
    let t = &fulgorart_core::config::get().tagger;
    t.local_batch_size.or(t.batch_size).map_or(20, |v| v.get())
}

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
    match cli.command {
        #[cfg(all(feature = "sqlite", feature = "import"))]
        Commands::Audit(args) => {
            return Ok(audit::run(args).await.unwrap_or_else(|err| {
                report_error!("audit failed: {err:#}");
                std::process::ExitCode::from(2)
            }))
        }
        #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
        Commands::Import(command) => match command {
            ImportCommand::GalleryDl(args) => gallery_dl_tool::run(args).await,
            ImportCommand::Local(args) => local::run(args).await,
            ImportCommand::Ingestor(args) => ingestor::run(args).await,
        },
        #[cfg(feature = "tag")]
        Commands::Tag(args) => tagger_tool::run(args).await,
    }?;
    Ok(std::process::ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn only_enabled_commands_appear() {
        Cli::command().debug_assert();
        let help = Cli::command().render_help().to_string();
        assert_eq!(help.contains("  import "), cfg!(feature = "import"));
        assert_eq!(help.contains("  tag "), cfg!(feature = "tag"));
        assert_eq!(
            help.contains("  audit "),
            cfg!(all(feature = "sqlite", feature = "import"))
        );
        for legacy in [
            "local",
            "gallery-dl",
            "ingestor",
            "tagger-tool",
            "remote-tagger",
        ] {
            assert!(Cli::try_parse_from(["cli", legacy]).is_err());
            assert!(!help.contains(legacy));
        }
    }

    #[cfg(all(feature = "import", any(feature = "sqlite", feature = "remote")))]
    #[test]
    fn import_subcommands_preserve_options() {
        for args in [
            vec!["local", "./movie.mp4", "--author", "Artist"],
            vec![
                "gallery-dl",
                "/staging",
                "--remove-imported",
                "--concurrency",
                "4",
            ],
            vec!["ingestor", "x", "login"],
            vec!["ingestor", "x", "--dry-run"],
            vec!["ingestor", "x"],
        ] {
            Cli::try_parse_from(["cli", "import"].into_iter().chain(args)).unwrap();
        }
    }

    #[cfg(feature = "tag")]
    #[test]
    fn stand_alone_inputs_exclude_queue_options() {
        Cli::try_parse_from(["cli", "tag", "--input", "a.jpg", "--input", "r2://key"]).unwrap();
        let queue = cfg!(any(feature = "sqlite", feature = "remote"));
        let help = Cli::command()
            .find_subcommand_mut("tag")
            .unwrap()
            .render_help()
            .to_string();
        assert_eq!(Cli::try_parse_from(["cli", "tag"]).is_ok(), queue);
        for flag in ["--batch-size", "--max-batches"] {
            assert_eq!(help.contains(flag), queue);
            assert_eq!(
                Cli::try_parse_from(["cli", "tag", flag, "2"]).is_ok(),
                queue
            );
            assert!(Cli::try_parse_from(["cli", "tag", flag, "0"]).is_err());
            assert!(Cli::try_parse_from(["cli", "tag", flag, "2", "--input", "a.jpg"]).is_err());
        }
    }
}
