use anyhow::Result;
use fulgorart_storage::{R2Client, R2Config};
use fulgorart_tagger::{TagPrediction, Wd14Tagger};
use serde::Serialize;

/// One line per input image: `tags` on success, `error` when that image failed.
#[derive(Serialize)]
struct TagResult {
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<TagPrediction>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  fulgorart-tagger-s3 r2://images/photo.jpg");
    eprintln!("  fulgorart-tagger-s3 r2://<key1> r2://<key2>");
}

fn is_r2_key(s: &str) -> bool {
    s.starts_with("r2://")
}

fn parse_args() -> Result<Vec<String>> {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_none() {
        print_usage();
        std::process::exit(1);
    }

    let mut keys: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                anyhow::bail!("Unknown option: {}", other);
            }
            item => {
                if !is_r2_key(item) {
                    anyhow::bail!("Only r2:// keys are supported, got '{}'", item);
                }
                keys.push(item.to_string());
            }
        }
    }

    if keys.is_empty() {
        print_usage();
        std::process::exit(1);
    }

    Ok(keys)
}

fn r2_config() -> Result<R2Config> {
    let config = R2Config::from_config(&fulgorart_core::config::get().storage);
    if config.access_key_id.is_empty() || config.secret_access_key.is_empty() {
        anyhow::bail!(
            "FULGORART_R2_ACCESS_KEY_ID and FULGORART_R2_SECRET_ACCESS_KEY are required for R2 mode"
        );
    }
    Ok(config)
}

#[cfg(not(feature = "gcp"))]
fn init_tracing() -> Result<()> {
    fulgorart_core::logging::init("tagger_s3")
}

#[cfg(feature = "gcp")]
fn init_tracing() -> Result<()> {
    use tracing_subscriber::prelude::*;
    tracing_subscriber::registry()
        // Cloud Run returns predictions through NOTICE events even at level=off.
        .with(fulgorart_core::logging::filter().add_directive("tag_result=info".parse()?))
        .with(tracing_stackdriver::layer())
        .try_init()?;
    Ok(())
}

#[cfg(not(feature = "gcp"))]
fn log_tag_result(result: &TagResult) -> Result<()> {
    let json = serde_json::to_string(result)?;
    println!("{json}");
    tracing::info!(target: "progress", "{json}");
    Ok(())
}

#[cfg(feature = "gcp")]
fn log_tag_result(result: &TagResult) -> Result<()> {
    tracing::info!(
        target: "tag_result",
        severity = %tracing_stackdriver::LogSeverity::Notice,
        "{}",
        serde_json::to_string(result)?
    );
    Ok(())
}

fn main() -> Result<()> {
    fulgorart_core::config::load()?;
    run_app().inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app() -> Result<()> {
    init_tracing()?;

    let keys = parse_args()?;
    let settings =
        fulgorart_tagger::TaggerConfig::from_config(&fulgorart_core::config::get().tagger);
    let tagger = Wd14Tagger::from_config(&settings)?;
    let r2_config = r2_config()?;
    let r2 = R2Client::new(&r2_config).await?;

    // Log each result as soon as it is ready, and keep going when one image
    // fails, so a single bad image doesn't lose the rest of the batch.
    let (mut processed, mut failed) = (0usize, 0usize);
    for raw_key in keys {
        let key = raw_key.strip_prefix("r2://").unwrap_or(raw_key.as_str());
        tracing::debug!(%key, bucket = r2.bucket(), "Fetching image from R2");
        let outcome = async {
            let bytes = r2.download(key).await?;
            tagger.tag(&bytes)
        }
        .await;
        let result = match outcome {
            Ok(tags) => TagResult {
                key: key.to_string(),
                tags: Some(tags),
                error: None,
            },
            Err(error) => {
                failed += 1;
                TagResult {
                    key: key.to_string(),
                    tags: None,
                    error: Some(format!("{error:#}")),
                }
            }
        };
        log_tag_result(&result)?;
        processed += 1;
    }

    tracing::info!(processed, failed, "Tagger processed file(s)");
    Ok(())
}
