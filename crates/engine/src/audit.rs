use anyhow::{ensure, Result};
use fulgorart_db::Db;
use fulgorart_storage::{original_key, thumbnail_key, Check, R2Client, R2Config};
use std::process::ExitCode;

#[derive(clap::Args)]
pub struct Args {
    /// Download and hash every original instead of requesting metadata
    #[arg(long)]
    full: bool,
    /// Maximum number of assets checked concurrently
    #[arg(long, default_value_t=2, value_parser=clap::value_parser!(u8).range(1..=8))]
    workers: u8,
}

pub async fn run(args: Args) -> Result<ExitCode> {
    let config = fulgorart_core::config::get();
    ensure!(
        config.storage.backend.as_deref().unwrap_or("r2") == "r2",
        "audit requires R2 storage"
    );
    ensure!(
        config.database.backend.as_deref().unwrap_or("sqlite") == "sqlite",
        "audit requires SQLite"
    );
    let db = Db::connect_read_only(&config.database_path()).await?;
    let assets = db.audit_assets().await?;
    let count = assets.len();
    let storage = R2Config::from_config(&config.storage);
    ensure!(
        !storage.access_key_id.is_empty() && !storage.secret_access_key.is_empty(),
        "missing R2 credentials"
    );
    let client = R2Client::new(&storage).await?;
    let mut tasks = tokio::task::JoinSet::new();
    let mut remaining = assets.into_iter();
    let (mut verified, mut size_only, mut thumbnails, mut issues, mut errors) = (0, 0, 0, 0, 0);
    for n in 1..=count {
        while tasks.len() < usize::from(args.workers) {
            let Some(asset) = remaining.next() else { break };
            let client = client.clone();
            tasks.spawn(async move {
                let original = client
                    .check_object(
                        &original_key(&asset.s3_key_base),
                        Some((asset.file_size, &asset.sha256)),
                        args.full,
                    )
                    .await;
                let thumbnail = client
                    .check_object(&thumbnail_key(&asset.s3_key_base), None, false)
                    .await;
                (asset.id, original, thumbnail)
            });
        }
        let (id, original, thumbnail) = tasks.join_next().await.expect("one task per asset")?;
        for (kind, result) in [("original", original), ("thumbnail", thumbnail)] {
            match result {
                Check::Verified => verified += 1,
                Check::SizeOnly => size_only += 1,
                Check::Nonempty => thumbnails += 1,
                Check::Issue(reason) => {
                    issues += 1;
                    report_error!("asset={id} object={kind} {reason}");
                }
                Check::Error(reason) => {
                    errors += 1;
                    report_error!("asset={id} object={kind} error={reason}");
                }
            }
        }
        if n % 500 == 0 {
            report!("checked={n}/{count}");
        }
    }
    report!("assets={count} originals_verified={verified} size_only={size_only} thumbnails_nonempty={thumbnails} issues={issues} errors={errors}");
    Ok(ExitCode::from(if errors > 0 {
        2
    } else {
        u8::from(issues > 0)
    }))
}
