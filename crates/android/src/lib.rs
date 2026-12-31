//! JNI is only a transport. The same requests can be exercised by host tests.
use anyhow::{ensure, Context, Result};
use fulgorart_core::config::Config;
use fulgorart_db::{Db, GalleryFilter};
use fulgorart_engine::{
    gallery_dl_tool, ingestor, local,
    session::{self, Event, Session},
    Commands, ImportCommand, TagArgs,
};
use fulgorart_ingestor::x;
use fulgorart_storage::{original_key, thumbnail_key, MediaStorage, R2Config};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[cfg(target_os = "android")]
mod jni_bridge;

#[derive(Deserialize)]
pub struct Request {
    config: Config,
    #[serde(default)]
    access: String,
    #[serde(default)]
    secret: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    client: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Action {
    Local {
        args: local::Args,
    },
    GalleryDl {
        args: gallery_dl_tool::Args,
    },
    Likes {
        args: ingestor::IngestOptions,
    },
    Tag {
        args: TagArgs,
    },
    Login,
    Callback {
        url: String,
    },
    Gallery {
        filter: GalleryFilter,
        query: String,
        trash: bool,
        offset: i64,
        post: Option<i64>,
    },
    Detail {
        id: i64,
        trash: bool,
    },
    Add {
        id: i64,
        name: String,
    },
    Remove {
        id: i64,
        tag: i64,
    },
    Edit {
        id: i64,
        title: String,
        caption: String,
    },
    Trash {
        id: i64,
        trash: bool,
    },
    TrashIds,
    Empty {
        ids: Vec<i64>,
    },
    Cleanup,
    Stats,
    Retry {
        id: i64,
    },
}

static LOGIN: Mutex<Option<x::LoginStart>> = Mutex::new(None);

fn command(action: Action) -> Result<Commands> {
    Ok(match action {
        Action::Local { args } => Commands::Import(ImportCommand::Local(args)),
        Action::GalleryDl { args } => Commands::Import(ImportCommand::GalleryDl(args)),
        Action::Likes { args } => Commands::Import(ImportCommand::Ingestor(ingestor::Args {
            source: ingestor::Source::X(ingestor::XArgs {
                command: None,
                options: args,
            }),
        })),
        Action::Tag { args } => {
            ensure!(
                (1..=100).contains(&args.batch_size) && args.max_batches != Some(0),
                "Invalid batch limits"
            );
            Commands::Tag(args)
        }
        _ => anyhow::bail!("Expected an engine command"),
    })
}

pub async fn invoke(request: Request, progress: Box<dyn Fn(Event) + Send + Sync>) -> Result<Value> {
    let Request {
        config,
        access,
        secret,
        token,
        client,
        action,
    } = request;
    let r2 = R2Config {
        bucket: config.storage.bucket.clone().unwrap_or_default(),
        endpoint: config.storage.endpoint.clone().unwrap_or_default(),
        access_key_id: access,
        secret_access_key: secret,
    };
    let x = x::XAppConfig {
        client_id: client,
        client_secret: None,
        redirect_uri: "art.fulgor.app://oauth/callback".into(),
        token_path: config.data_dir().join("x-token.json"),
    };
    match action {
        Action::Login => {
            ensure!(!x.client_id.is_empty(), "Set the X client ID first");
            let start = x::login_start(&x)?;
            let value = json!({"url":start.authorize_url});
            *LOGIN.lock().unwrap() = Some(start);
            return Ok(value);
        }
        Action::Callback { url } => {
            ensure!(
                url.starts_with("art.fulgor.app://oauth/callback?"),
                "Invalid callback"
            );
            let start = LOGIN.lock().unwrap().take().context("Restart X login")?;
            let user = x::login_finish(&x, &start, &url).await?;
            return Ok(json!({"user":user.username}));
        }
        Action::Local { .. }
        | Action::GalleryDl { .. }
        | Action::Likes { .. }
        | Action::Tag { .. } => {
            session::execute(
                Session {
                    config,
                    r2,
                    worker_token: token,
                    x,
                    progress,
                },
                command(action)?,
            )
            .await?;
            return Ok(json!({}));
        }
        _ => (),
    }
    ensure!(
        config.database.backend.as_deref() != Some("remote"),
        "Remote workers support import and tagging only"
    );
    let db = Db::connect(&config.database_path()).await?;
    let storage = MediaStorage::open(&config.storage, r2).await?;
    db.bind_storage(&storage.location()).await?;
    library(action, &db, &storage).await
}

async fn media(
    storage: &MediaStorage,
    asset: &fulgorart_db::ImageAssetRow,
    thumb: bool,
) -> Result<String> {
    let key = if thumb {
        thumbnail_key(&asset.s3_key_base)
    } else {
        original_key(&asset.s3_key_base)
    };
    match storage {
        MediaStorage::Local(_) => Ok(storage.local_path(&key)?.to_string_lossy().into_owned()),
        MediaStorage::R2(r) => {
            let mime = if thumb {
                fulgorart_storage::thumbnail_content_type(&asset.content_type)
            } else {
                &asset.content_type
            };
            r.presigned_playback_url(&key, std::time::Duration::from_secs(3600), mime)
                .await
        }
    }
}

async fn library(action: Action, db: &Db, storage: &MediaStorage) -> Result<Value> {
    match action {
        Action::Gallery {
            mut filter,
            query,
            trash,
            offset,
            post,
        } => {
            filter.trash = trash;
            for t in query.split_whitespace().take(50) {
                match t.strip_prefix('-') {
                    Some("") => (),
                    Some(v) => filter.exclude.push(v.into()),
                    None => filter.include.push(t.into()),
                }
            }
            let rows = match post {
                Some(id) => db.gallery_post(&filter, id).await?,
                None => db.gallery_groups(&filter, 48, offset).await?,
            };
            let mut items = Vec::new();
            for row in rows {
                let thumb = media(storage, &row.asset, true).await?;
                items.push(json!({"id":row.asset.id,"post":row.asset.post_id,"count":row.group_size,"thumb":thumb,"video":row.asset.content_type.starts_with("video/")}));
            }
            return Ok(json!({"items":items}));
        }
        Action::Detail { id, trash } => {
            let (asset, meta) = db
                .image_metadata(id, trash)
                .await?
                .context("Missing artwork")?;
            return Ok(
                json!({"video":asset.content_type.starts_with("video/"),"original":media(storage,&asset,false).await?,"meta":meta,"tags":db.image_tag_details(id).await?}),
            );
        }
        Action::Add { id, name } => {
            ensure!(
                !name.trim().is_empty() && db.get_image_asset_by_id(id).await?.is_some(),
                "Invalid tag or artwork"
            );
            let tag = db.get_or_create_tag(name.trim(), None).await?;
            db.add_manual_tag(id, tag.id).await?;
        }
        Action::Remove { id, tag } => {
            ensure!(
                db.get_image_asset_by_id(id).await?.is_some(),
                "Artwork unavailable"
            );
            db.delete_image_tag(id, tag).await?;
        }
        Action::Edit { id, title, caption } => db.edit_local_metadata(id, &title, &caption).await?,
        Action::Trash { id, trash } => {
            db.set_trashed(id, trash).await?;
        }
        Action::TrashIds => return Ok(json!({"ids":db.trash_ids().await?})),
        Action::Stats => {
            return Ok(
                json!({"sources":db.dashboard_sources().await?,"pending":db.pending_trash_count().await?}),
            )
        }
        Action::Retry { id } => db.retry_failed_tag(id).await?,
        Action::Empty { .. } | Action::Cleanup => {
            if let Action::Empty { ids } = action {
                ensure!(db.empty_trash(&ids).await?, "Trash changed. Review again.")
            }
            for base in db.pending_trash_deletes().await? {
                storage.delete_media(&base).await?;
                db.finish_trash_delete(&base).await?;
            }
        }
        _ => anyhow::bail!("Expected a library operation"),
    }
    Ok(json!({}))
}

// The worker owns a private directory. Streaming events to disk avoids JNI
// callbacks on runtime threads and preserves results after activity recreation.
pub async fn dispatch(input: &str, job: Option<PathBuf>) -> Result<Value> {
    use std::io::Write;
    let files = Arc::new(Mutex::new(()));
    let dir = job.clone();
    let work = invoke(
        serde_json::from_str(input)?,
        Box::new(move |event| {
            let Some(dir) = &dir else { return };
            let _lock = files.lock().unwrap();
            let (file, text) = match event {
                Event::Prediction(line) => ("predictions.jsonl", line.to_string()),
                Event::Imported(id) => ("ids", id.to_string()),
                Event::Progress(s) | Event::Error(s) => ("progress", s),
            };
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(file))
            {
                let _ = writeln!(f, "{text}");
            }
        }),
    );
    let Some(job) = job else { return work.await };
    tokio::select! {
        r=work=>r,
        _=async{while !job.join("cancel").exists(){tokio::time::sleep(std::time::Duration::from_millis(300)).await;}}=>anyhow::bail!("Cancelled")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_media_round_trip() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let input = root.join("share.png");
        image::RgbaImage::new(8, 12).save(&input)?;
        let request = |mut action: Value| {
            action["config"] = json!({"database":{"backend":"sqlite","path":root.join("db")},
                "storage":{"backend":"local","path":root.join("media")}});
            action.to_string()
        };
        let import = request(json!({"op":"local","args":{"path":input,"source_type":"local"}}));
        for _ in 0..2 {
            dispatch(&import, Some(root.to_owned())).await?;
        }
        assert_eq!(std::fs::read_to_string(root.join("ids"))?, "1\n");
        let gallery =
            request(json!({"op":"gallery","filter":{},"query":"","trash":false,"offset":0}));
        let rows = dispatch(&gallery, None).await?;
        assert_eq!(rows["items"].as_array().unwrap().len(), 1);
        let thumb = std::path::Path::new(rows["items"][0]["thumb"].as_str().unwrap());
        assert!(thumb.exists());
        dispatch(&request(json!({"op":"add","id":1,"name":"drawing"})), None).await?;
        dispatch(
            &request(json!({"op":"edit","id":1,"title":"Title","caption":"caption"})),
            None,
        )
        .await?;
        let detail = dispatch(&request(json!({"op":"detail","id":1,"trash":false})), None).await?;
        assert_eq!(detail["tags"][0]["name"], "drawing");
        assert_eq!(detail["meta"]["title"], "Title");
        let original = std::path::Path::new(detail["original"].as_str().unwrap());
        assert_eq!(std::fs::read(original)?, std::fs::read(&input)?);
        for trash in [true, false, true] {
            dispatch(&request(json!({"op":"trash","id":1,"trash":trash})), None).await?;
            assert_eq!(
                dispatch(&gallery, None).await?["items"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                trash
            );
        }
        assert!(dispatch(&request(json!({"op":"empty","ids":[2]})), None)
            .await
            .is_err());
        dispatch(&request(json!({"op":"empty","ids":[1]})), None).await?;
        assert!(input.exists() && !original.exists() && !thumb.exists());
        Ok(())
    }
}
