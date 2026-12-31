//! Storing one item: the shared path for every importer (`gallery-dl`,
//! `ingestor x`, `local`): dedup by sha256, decode check, post/author rows, R2
//! upload with thumbnail, automatic tagging for images only.

pub(crate) mod files;
pub(crate) mod video;

use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
pub(crate) use fulgorart_core::repository::{ImportAuthor, ImportPost};
use fulgorart_core::repository::{
    ImportCheck, ImportRepository, Upload, UploadClaim, UploadRequest, RENEW_SECONDS,
};
use fulgorart_storage::{image_preview, MediaStorage, Preview};
use sha2::Digest;

/// File imports retain only a path, and the X adapter hands over its existing buffer.
#[derive(Clone)]
pub(crate) enum Original {
    Bytes(bytes::Bytes),
    ImageFile(PathBuf),
    Video(PathBuf),
}

struct Fingerprint {
    digest: [u8; 32],
    size: u64,
}

impl Original {
    async fn fingerprint(&self) -> Result<Fingerprint> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut hash = sha2::Sha256::new();
            let size = match source {
                Self::Bytes(data) => {
                    hash.update(&data);
                    data.len() as u64
                }
                Self::ImageFile(path) | Self::Video(path) => {
                    let mut file = std::fs::File::open(&path)
                        .with_context(|| format!("read {}", path.display()))?;
                    std::io::copy(&mut file, &mut hash)?
                }
            };
            Ok(Fingerprint {
                digest: hash.finalize().into(),
                size,
            })
        })
        .await?
    }

    async fn preview(&self) -> Result<Preview> {
        // Parallel imports can hash and upload concurrently, but must not add
        // up multiple large decoder working sets. Release before any PUT.
        static DECODE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = DECODE.acquire().await?;
        if let Self::Video(path) = self {
            return video::prepare(path).await;
        }
        let source = self.clone();
        let mib = crate::session::CURRENT
            .try_with(|s| s.config.ingest.decode_memory_mib)
            .unwrap_or_else(|_| fulgorart_core::config::get().ingest.decode_memory_mib)
            .map_or(256, |n| u64::from(n.get()));
        let limit = mib * 1024 * 1024;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match source {
                Self::Bytes(data) => image_preview(Cursor::new(data), limit),
                Self::ImageFile(path) => {
                    image_preview(BufReader::new(std::fs::File::open(path)?), limit)
                }
                Self::Video(_) => unreachable!(),
            }
        })
        .await?
    }
}

/// Where originals and previews go. R2 in production, a fake in tests.
#[async_trait]
pub(crate) trait MediaStore: Send + Sync {
    async fn upload_with_thumbnail(&self, upload: &Upload, media: Media) -> Result<()>;
}

#[async_trait]
impl MediaStore for Option<MediaStorage> {
    async fn upload_with_thumbnail(&self, upload: &Upload, media: Media) -> Result<()> {
        match (self, &upload.urls, media.original) {
            (Some(r2), None, Original::Bytes(bytes)) => {
                r2.upload_bytes_with_thumbnail(&upload.key, bytes, media.preview, media.digest)
                    .await
            }
            (Some(r2), None, Original::ImageFile(path) | Original::Video(path)) => {
                r2.upload_file_with_thumbnail(&upload.key, &path, media.preview, media.digest)
                    .await
            }
            (None, Some(urls), Original::Bytes(bytes)) => {
                fulgorart_storage::upload_signed_bytes(urls, bytes, media.preview).await
            }
            (None, Some(urls), Original::ImageFile(path) | Original::Video(path)) => {
                fulgorart_storage::upload_signed_file(urls, &path, media.preview).await
            }
            _ => anyhow::bail!("upload grant does not match storage backend"),
        }
    }
}

/// One image file to store.
pub(crate) struct ImportImage {
    pub data: Original,
    /// Original name without extension, retained for display.
    pub filename: String,
    /// Where it was downloaded from, if known.
    pub source_url: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum ImportOutcome {
    Uploaded {
        image_id: i64,
        key: String,
    },
    /// Same bytes are already stored (sha256), possibly under another post.
    Duplicate {
        sha256: String,
        promoted: bool,
    },
    /// The file could not be decoded.
    /// Nothing was written; fix the file and import again.
    Rejected(String),
}

pub(crate) struct Media {
    pub(crate) original: Original,
    pub(crate) preview: Preview,
    digest: [u8; 32],
}

pub(crate) async fn import_image(
    db: &dyn ImportRepository,
    store: &dyn MediaStore,
    post: &ImportPost,
    image: ImportImage,
) -> Result<ImportOutcome> {
    let hash = image.data.fingerprint().await?;
    // A second gallery task can reach the same file before the first commits.
    // Serialize matching prefixes in memory. Repository leases still arbitrate
    // across processes, without any per-upload files on disk.
    static UPLOADS: [tokio::sync::Mutex<()>; 256] =
        [const { tokio::sync::Mutex::const_new(()) }; 256];
    let _guard = UPLOADS[usize::from(hash.digest[0])].lock().await;
    store_media(db, store, post, image, hash).await
}

/// Local posts default to a content-derived ID, independent of the filename.
pub(crate) async fn import_local_file(
    db: &dyn ImportRepository,
    store: &dyn MediaStore,
    path: &Path,
    make_post: impl FnOnce(&str) -> ImportPost,
) -> Result<ImportOutcome> {
    let mut input = ImportImage::file(path, None)?;
    if video::is_video_input(path).await? {
        input.data = Original::Video(path.to_owned());
    }
    let hash = input.data.fingerprint().await?;
    let sha256 = hex::encode(hash.digest);
    let post = make_post(&sha256);
    store_media(db, store, &post, input, hash).await
}

async fn store_media(
    db: &dyn ImportRepository,
    store: &dyn MediaStore,
    post: &ImportPost,
    input: ImportImage,
    hash: Fingerprint,
) -> Result<ImportOutcome> {
    let sha256 = hex::encode(hash.digest);
    let check = ImportCheck {
        post: post.clone(),
        sha256: sha256.clone(),
    };
    if let Some(promoted) = db.check_completed_import(check.clone()).await? {
        return Ok(ImportOutcome::Duplicate { sha256, promoted });
    }

    // Finish validation and drop all decoded pixels before claiming a row.
    let preview = match input.data.preview().await {
        Ok(preview) => preview,
        Err(error) => return Ok(ImportOutcome::Rejected(format!("{error:#}"))),
    };
    let request = UploadRequest {
        check,
        filename: input.filename,
        width: preview.width,
        height: preview.height,
        file_size: hash.size.try_into()?,
        content_type: preview.content_type.to_owned(),
        source_url: input.source_url,
    };
    let upload = match db.claim_upload(request).await? {
        UploadClaim::Duplicate { promoted } => {
            return Ok(ImportOutcome::Duplicate { sha256, promoted })
        }
        UploadClaim::Busy => anyhow::bail!("another worker is uploading {sha256}, retry later"),
        UploadClaim::Owned(upload) => upload,
    };
    let media = Media {
        original: input.data,
        preview,
        digest: hash.digest,
    };

    // Dropping the losing future stops renewals when the upload ends, and
    // cancels transfers if we can no longer confirm ownership.
    let renew = async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(RENEW_SECONDS)).await;
            db.renew_upload(upload.lease.clone())
                .await
                .context("renew upload lease")?;
        }
    };
    let result = tokio::select! {
        result = store.upload_with_thumbnail(&upload, media) => result,
        result = renew => result,
    };
    if let Err(error) = result {
        db.release_upload(upload.lease)
            .await
            .context("upload failed and releasing the claim failed too")?;
        return Err(error.context(format!("upload to {}", upload.key)));
    }
    let image_id = upload.lease.id;
    db.complete_upload(upload.lease).await?;
    Ok(ImportOutcome::Uploaded {
        image_id,
        key: upload.key,
    })
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use fulgorart_db::Db;
    use std::sync::Mutex;

    /// Records uploads; fails them while `fail` is set.
    #[derive(Default)]
    struct FakeStore {
        fail: Mutex<bool>,
        uploads: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl MediaStore for FakeStore {
        async fn upload_with_thumbnail(&self, upload: &Upload, _media: Media) -> Result<()> {
            if *self.fail.lock().unwrap() {
                anyhow::bail!("simulated R2 outage");
            }
            self.uploads.lock().unwrap().push(upload.key.clone());
            Ok(())
        }
    }

    async fn temp_db(name: &str) -> Db {
        let path =
            std::env::temp_dir().join(format!("fulgorart-import-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::connect(&path).await.unwrap()
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(w, h)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn post() -> ImportPost {
        ImportPost {
            source_type: "pixiv".into(),
            source_post_id: "1".into(),
            source_post_url: "https://example.invalid/artworks/1".into(),
            raw_json: Some(r#"{"tags":["sky"]}"#.into()),
            author: Some(ImportAuthor {
                source_author_id: "9".into(),
                name: Some("artist".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn image(data: Vec<u8>) -> ImportImage {
        ImportImage {
            data: Original::Bytes(data.into()),
            filename: "1_p0".into(),
            source_url: None,
        }
    }

    #[tokio::test]
    async fn uploads_new_image_and_skips_duplicate() {
        let (db, store) = (temp_db("new").await, FakeStore::default());
        let first = import_image(&db, &store, &post(), image(png(4, 3)))
            .await
            .unwrap();
        let ImportOutcome::Uploaded { image_id, .. } = first else {
            panic!("{first:?}")
        };
        let asset = db.get_image_asset_by_id(image_id).await.unwrap().unwrap();
        let saved = db
            .get_post_by_id(asset.post_id.unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.raw_json, post().raw_json);
        assert_eq!(
            (asset.width, asset.height, asset.content_type.as_str()),
            (Some(4), Some(3), "image/png")
        );
        assert_eq!(
            db.get_pending_tag_jobs(10).await.unwrap().len(),
            1,
            "queued for tagging"
        );

        let again = import_image(&db, &store, &post(), image(png(4, 3)))
            .await
            .unwrap();
        assert!(
            matches!(again, ImportOutcome::Duplicate { .. }),
            "{again:?}"
        );
        assert_eq!(store.uploads.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn duplicates_only_move_up_in_priority_and_keep_the_asset_and_jobs() {
        let (db, store) = (temp_db("priority").await, FakeStore::default());
        let bytes = png(4, 3);
        let source = |kind: &str, id: &str| ImportPost {
            source_type: kind.into(),
            source_post_id: id.into(),
            title: Some(kind.into()),
            ..post()
        };
        let first = import_image(&db, &store, &source("x", "1"), image(bytes.clone()))
            .await
            .unwrap();
        let ImportOutcome::Uploaded { image_id, key } = first else {
            panic!()
        };
        let job = db.get_pending_tag_jobs(10).await.unwrap()[0].id;
        let tag = db.insert_tag("sky", None).await.unwrap();
        db.insert_image_tag(image_id, tag.id, "manual", None)
            .await
            .unwrap();

        for (kind, id, promoted, expected) in [
            ("pixiv", "2", true, "2"),
            ("x", "3", false, "2"),
            ("fanbox", "4", true, "4"),
            ("fanbox", "5", false, "4"),
            ("pixiv", "6", false, "4"),
            ("other", "7", false, "4"),
        ] {
            let result = import_image(&db, &store, &source(kind, id), image(bytes.clone()))
                .await
                .unwrap();
            assert!(
                matches!(result, ImportOutcome::Duplicate { promoted: p, .. } if p == promoted)
            );
            let asset = db.get_image_asset_by_id(image_id).await.unwrap().unwrap();
            let saved = db
                .get_post_by_id(asset.post_id.unwrap())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.source_post_id, expected);
            assert_eq!(asset.s3_key_base, key);
        }
        assert_eq!(db.get_image_tags(image_id).await.unwrap()[0].id, tag.id);
        let jobs = db.get_pending_tag_jobs(10).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, job);
        assert_eq!(store.uploads.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn busy_import_is_deferred_until_released() -> Result<()> {
        let (db, store) = (temp_db("resume").await, FakeStore::default());
        let data = png(8, 8);
        let request = UploadRequest {
            check: ImportCheck {
                post: post(),
                sha256: hex::encode(sha2::Sha256::digest(&data)),
            },
            filename: "1_p0".into(),
            width: 8,
            height: 8,
            file_size: data.len() as i64,
            content_type: "image/png".into(),
            source_url: None,
        };
        let UploadClaim::Owned(first) = db.claim_upload(request).await? else {
            panic!()
        };
        let error = import_image(&db, &store, &post(), image(data.clone()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("another worker"));
        assert!(store.uploads.lock().unwrap().is_empty());
        db.release_upload(first.lease.clone()).await?;
        let ImportOutcome::Uploaded { image_id, key } =
            import_image(&db, &store, &post(), image(data)).await?
        else {
            panic!()
        };
        assert_eq!(image_id, first.lease.id);
        assert_ne!(key, first.key);
        assert_eq!(*store.uploads.lock().unwrap(), [key]);
        assert_eq!(db.get_pending_tag_jobs(10).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_truncated_image_without_writing() {
        let (db, store) = (temp_db("truncated").await, FakeStore::default());
        let mut data = png(64, 64);
        data.truncate(data.len() / 2);
        let outcome = import_image(&db, &store, &post(), image(data))
            .await
            .unwrap();
        assert!(matches!(outcome, ImportOutcome::Rejected(_)), "{outcome:?}");
        assert!(db.list_image_assets(1, 10).await.unwrap().is_empty());
        assert!(store.uploads.lock().unwrap().is_empty());
    }

    // Regression: a failed upload used to leave the row behind, so every later
    // import skipped the image as a duplicate and it was never uploaded.
    #[tokio::test]
    async fn failed_upload_is_retried_on_next_import() {
        let (db, store) = (temp_db("retry").await, FakeStore::default());
        *store.fail.lock().unwrap() = true;
        assert!(import_image(&db, &store, &post(), image(png(5, 5)))
            .await
            .is_err());
        assert!(
            db.list_image_assets(1, 10).await.unwrap().is_empty(),
            "claim released"
        );

        *store.fail.lock().unwrap() = false;
        let retry = import_image(&db, &store, &post(), image(png(5, 5)))
            .await
            .unwrap();
        assert!(matches!(retry, ImportOutcome::Uploaded { .. }), "{retry:?}");
    }
}
