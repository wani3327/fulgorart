use anyhow::Result;
use std::path::PathBuf;

use fulgorart_ingestor::{grab, save_grabbed_posts, x::XAppConfig, PixivAdapter, XAdapter};

fn output_dir_from_args(default_output_dir: &str) -> PathBuf {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        return PathBuf::from(arg);
    }
    PathBuf::from(default_output_dir)
}

fn main() -> Result<()> {
    fulgorart_core::config::load()?;
    run_app().inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app() -> Result<()> {
    fulgorart_core::logging::init("ingestor")?;
    let output_dir = output_dir_from_args(
        fulgorart_core::config::get()
            .ingest
            .output_dir
            .as_deref()
            .unwrap_or("./data/ingestor"),
    );

    let mut posts = Vec::new();
    let pixiv = PixivAdapter::new(
        std::env::var("PIXIV_ACCESS_TOKEN")?.as_str(),
        fulgorart_core::config::get().ingest.pixiv.user_id.clone(),
    );
    let x = XAdapter::new(XAppConfig::from_config(
        &fulgorart_core::config::get().ingest.x,
        PathBuf::from("./data/x-token.json"),
    )?)?;

    posts.extend(grab(&pixiv).await?);
    posts.extend(grab(&x).await?);

    let saved = save_grabbed_posts(&output_dir, &posts).await?;

    tracing::info!(saved, output_dir = %output_dir.display(), "Ingestor finished");
    Ok(())
}
