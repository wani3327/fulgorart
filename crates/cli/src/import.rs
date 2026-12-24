//! Storing one item: the shared path for every importer (`gallery-dl`,
//! `ingestor x`, `local`): dedup by sha256, decode check, post/author rows, R2
//! upload with thumbnail, automatic tagging for images only.

pub(crate) mod files;
pub(crate) mod video;

use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use fulgorart_db::{Db, GalleryImportAuthorArgs, GalleryImportImageArgs, GalleryImportPostArgs};
use fulgorart_storage::{image_preview, Preview, R2Client};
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
        let limit = decode_limit()?;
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

fn decode_limit() -> Result<u64> {
    let mib = std::env::var("FULGORART_DECODE_MEMORY_MIB")
        .unwrap_or_else(|_| "256".into())
        .parse::<std::num::NonZeroU32>()
        .context("FULGORART_DECODE_MEMORY_MIB must be a positive integer")?;
    Ok(u64::from(mib.get()) * 1024 * 1024)
}

/// Where originals and previews go. R2 in production, a fake in tests.
#[async_trait]
pub(crate) trait MediaStore: Send + Sync {
    async fn upload_with_thumbnail(&self, key_base: &str, media: Media) -> Result<()>;
}

#[async_trait]
impl MediaStore for R2Client {
    async fn upload_with_thumbnail(&self, key_base: &str, media: Media) -> Result<()> {
        match media.original {
            Original::Bytes(bytes) => {
                self.upload_bytes_with_thumbnail(key_base, bytes, media.preview)
                    .await
            }
            Original::ImageFile(path) | Original::Video(path) => {
                self.upload_file_with_thumbnail(key_base, &path, media.preview, media.digest)
                    .await
            }
        }
    }
}

/// The post an image belongs to.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ImportPost {
    /// `post.source_type`, also the R2 key prefix (e.g. "pixiv", "x").
    pub source_type: String,
    pub source_post_id: String,
    pub source_post_url: String,
    pub posted_at: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub raw_json: Option<String>,
    pub author: Option<ImportAuthor>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ImportAuthor {
    pub source_author_id: String,
    pub name: Option<String>,
    pub url: Option<String>,
    pub profile_url: Option<String>,
}

/// One image file to store.
pub(crate) struct ImportImage {
    pub data: Original,
    /// Name without extension, stored on the row and used in provider import keys.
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
    db: &Db,
    store: &dyn MediaStore,
    post: &ImportPost,
    image: ImportImage,
) -> Result<ImportOutcome> {
    let hash = image.data.fingerprint().await?;
    let key = R2Client::canonical_key_base(&post.source_type, &image.filename);
    store_media(db, store, post, image, hash, &key).await
}

/// Use the content hash for local storage so files with the same name in
/// different folders can never overwrite each other.
pub(crate) async fn import_local_file(
    db: &Db,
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
    let key = R2Client::canonical_key_base(&post.source_type, &sha256);
    store_media(db, store, &post, input, hash, &key).await
}

async fn store_media(
    db: &Db,
    store: &dyn MediaStore,
    post: &ImportPost,
    input: ImportImage,
    hash: Fingerprint,
    key: &str,
) -> Result<ImportOutcome> {
    let sha256 = hex::encode(hash.digest);
    let author = post.author.as_ref().map(|a| GalleryImportAuthorArgs {
        source_author_id: &a.source_author_id,
        name: a.name.as_deref(),
        url: a.url.as_deref(),
        profile_url: a.profile_url.as_deref(),
    });
    let post = GalleryImportPostArgs {
        source_type: &post.source_type,
        source_post_id: &post.source_post_id,
        source_post_url: &post.source_post_url,
        uploaded_at: post.posted_at.as_deref(),
        title: post.title.as_deref(),
        caption: post.caption.as_deref(),
        raw_json: post.raw_json.as_deref(),
    };
    let _lock = db
        .lock_upload(hash.digest[0])
        .await
        .context("Could not acquire the database upload lock")?;
    if let Some(promoted) = db
        .check_completed_import(&sha256, &post, author.as_ref())
        .await?
    {
        return Ok(ImportOutcome::Duplicate { sha256, promoted });
    }

    // Finish validation and drop all decoded pixels before claiming a row.
    let preview = match input.data.preview().await {
        Ok(preview) => preview,
        Err(error) => return Ok(ImportOutcome::Rejected(format!("{error:#}"))),
    };
    let claimed = db
        .claim_gallery_image_upload(
            &post,
            author.as_ref(),
            &GalleryImportImageArgs {
                sha256: &sha256,
                s3_key_base: key,
                filename: Some(&input.filename),
                width: Some(i64::from(preview.width)),
                height: Some(i64::from(preview.height)),
                file_size: Some(hash.size.try_into()?),
                content_type: preview.content_type,
                source_url: input.source_url.as_deref(),
            },
        )
        .await?;

    let claimed = match claimed.claimed_upload {
        Some(new) => new,
        None => {
            let promoted = db.promote_image_source(&sha256, claimed.post.id).await?;
            // An interrupted upload still needs both PUTs at its original keys.
            match db.interrupted_upload(&sha256).await? {
                Some(previous) => previous,
                None => return Ok(ImportOutcome::Duplicate { sha256, promoted }),
            }
        }
    };
    let key = claimed.asset.s3_key_base.clone();

    let media = Media {
        original: input.data,
        preview,
        digest: hash.digest,
    };
    match store.upload_with_thumbnail(&key, media).await {
        Ok(()) => {
            db.complete_upload(&claimed).await?;
            Ok(ImportOutcome::Uploaded {
                image_id: claimed.asset.id,
                key,
            })
        }
        Err(error) => {
            db.release_image_asset_claim(claimed.asset.id)
                .await
                .context("upload failed and releasing the claim failed too")?;
            Err(error.context(format!("upload to {key}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records uploads; fails them while `fail` is set.
    #[derive(Default)]
    struct FakeStore {
        fail: Mutex<bool>,
        uploads: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl MediaStore for FakeStore {
        async fn upload_with_thumbnail(&self, key_base: &str, _media: Media) -> Result<()> {
            if *self.fail.lock().unwrap() {
                anyhow::bail!("simulated R2 outage");
            }
            self.uploads.lock().unwrap().push(key_base.to_owned());
            Ok(())
        }
    }

    async fn temp_db(name: &str) -> Db {
        let path = std::env::temp_dir().join(format!("fulgorart-import-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::connect(&path).await.unwrap()
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(w, h).write_to(&mut out, image::ImageFormat::Png).unwrap();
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
        let first = import_image(&db, &store, &post(), image(png(4, 3))).await.unwrap();
        let ImportOutcome::Uploaded { image_id, .. } = first else { panic!("{first:?}") };
        let asset = db.get_image_asset_by_id(image_id).await.unwrap().unwrap();
        let saved = db.get_post_by_id(asset.post_id.unwrap()).await.unwrap().unwrap();
        assert_eq!(saved.raw_json, post().raw_json);
        assert_eq!((asset.width, asset.height, asset.content_type.as_str()), (Some(4), Some(3), "image/png"));
        assert_eq!(db.get_pending_tag_jobs(10).await.unwrap().len(), 1, "queued for tagging");

        let again = import_image(&db, &store, &post(), image(png(4, 3))).await.unwrap();
        assert!(matches!(again, ImportOutcome::Duplicate { .. }), "{again:?}");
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
        let first = import_image(&db, &store, &source("x", "1"), image(bytes.clone())).await.unwrap();
        let ImportOutcome::Uploaded { image_id, key } = first else { panic!() };
        let job = db.get_pending_tag_jobs(10).await.unwrap()[0].id;
        let tag = db.insert_tag("sky", None).await.unwrap();
        db.insert_image_tag(image_id, tag.id, "manual", None).await.unwrap();

        for (kind, id, promoted, expected) in [
            ("pixiv", "2", true, "2"),
            ("x", "3", false, "2"),
            ("fanbox", "4", true, "4"),
            ("fanbox", "5", false, "4"),
            ("pixiv", "6", false, "4"),
            ("other", "7", false, "4"),
        ] {
            let result = import_image(&db, &store, &source(kind, id), image(bytes.clone())).await.unwrap();
            assert!(matches!(result, ImportOutcome::Duplicate { promoted: p, .. } if p == promoted));
            let asset = db.get_image_asset_by_id(image_id).await.unwrap().unwrap();
            let saved = db.get_post_by_id(asset.post_id.unwrap()).await.unwrap().unwrap();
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
    async fn interrupted_upload_resumes_after_lock_is_released() {
        let (db, store) = (temp_db("resume").await, FakeStore::default());
        let data = png(8, 8);
        let sha = hex::encode(sha2::Sha256::digest(&data));
        let bucket = sha2::Sha256::digest(&data)[0];
        let lock = db.lock_upload(bucket).await.unwrap();
        let claim = db
            .claim_image_asset_upload_with_filename(
                None, &sha, "original-key", None, None, None, None, "image/png", None,
            )
            .await.unwrap().unwrap();
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(100),
            import_image(&db, &store, &post(), image(data.clone())),
        ).await.is_err());
        assert!(store.uploads.lock().unwrap().is_empty());
        drop(lock);

        let result = import_image(&db, &store, &post(), image(data)).await.unwrap();
        assert_eq!(result, ImportOutcome::Uploaded {
            image_id: claim.asset.id,
            key: "original-key".into(),
        });
        assert_eq!(*store.uploads.lock().unwrap(), ["original-key"]);
        assert_eq!(db.get_pending_tag_jobs(10).await.unwrap()[0].id, claim.job.id);
    }

    #[tokio::test]
    async fn rejects_truncated_image_without_writing() {
        let (db, store) = (temp_db("truncated").await, FakeStore::default());
        let mut data = png(64, 64);
        data.truncate(data.len() / 2);
        let outcome = import_image(&db, &store, &post(), image(data)).await.unwrap();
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
        assert!(import_image(&db, &store, &post(), image(png(5, 5))).await.is_err());
        assert!(db.list_image_assets(1, 10).await.unwrap().is_empty(), "claim released");

        *store.fail.lock().unwrap() = false;
        let retry = import_image(&db, &store, &post(), image(png(5, 5))).await.unwrap();
        assert!(matches!(retry, ImportOutcome::Uploaded { .. }), "{retry:?}");
    }
}
