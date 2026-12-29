//! `cli import gallery-dl`: import files downloaded by gallery-dl.
//!
//! Metadata comes from the `<file>.<ext>.json` sidecars gallery-dl writes with
//! `--write-metadata` (default), or from a `gallery-dl -J` dump. Each image is
//! stored through the shared import path (`crate::import`).

mod metadata;

use std::collections::HashMap;
use std::io::{self, BufReader, Read};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Args as ClapArgs;
use fulgorart_core::repository::ImportRepository;
use serde::de::{Deserializer, SeqAccess, Visitor};
use serde_json::Value;

use crate::import::files::{is_image, walk, Summary};
use crate::import::{self, ImportImage, ImportOutcome, MediaStore};

#[derive(Debug, Clone, ClapArgs, serde::Deserialize)]
pub struct Args {
    /// Directory containing files downloaded by gallery-dl (searched recursively)
    pub image_dir: PathBuf,
    /// Metadata source. Omit to read the `<file>.<ext>.json` sidecars written by
    /// `gallery-dl --write-metadata`. Otherwise a `gallery-dl -J` dump (its
    /// type-3 entries are used), or `-` to read that dump from stdin
    pub json_file: Option<PathBuf>,
    /// Delete each file (and its sidecar) once it is stored or found to be a
    /// duplicate, so only files that need attention stay in the directory
    #[arg(long)]
    pub remove_imported: bool,
    /// Maximum concurrent imports. Uploads can overlap while image decoding runs one at a time.
    #[arg(long, default_value_t = fulgorart_core::config::get().ingest.concurrency.unwrap_or(NonZeroUsize::MIN))]
    pub concurrency: NonZeroUsize,
}

/// One file to import and what its metadata says.
struct WorkItem {
    path: PathBuf,
    sidecar: Option<PathBuf>,
    entry: metadata::Entry,
}

enum Items {
    Sidecars(std::vec::IntoIter<PathBuf>),
    Dump(std::vec::IntoIter<WorkItem>),
}

impl Items {
    fn next(&mut self, summary: &mut Summary) -> Option<WorkItem> {
        match self {
            Self::Sidecars(paths) => paths.find_map(|path| read_sidecar(path, summary)),
            Self::Dump(items) => items.next(),
        }
    }
}

pub async fn run(args: Args) -> Result<()> {
    let mut summary = Summary::default();
    let items = match &args.json_file {
        None => items_from_sidecars(&args.image_dir, &mut summary)?,
        Some(path) => {
            let input: Box<dyn Read> =
                if path.as_os_str() == "-" {
                    Box::new(io::stdin().lock())
                } else {
                    Box::new(std::fs::File::open(path).with_context(|| {
                        format!("Failed to open JSON file '{}'", path.display())
                    })?)
                };
            let items = items_from_dump(&args.image_dir, BufReader::new(input), &mut summary)?;
            Items::Dump(items.into_iter())
        }
    };

    let backend = crate::backend::connect(false).await?;
    import_items(
        backend.repo,
        Arc::new(backend.storage),
        items,
        args.concurrency,
        args.remove_imported,
        &mut summary,
    )
    .await
}

async fn import_items(
    db: Arc<dyn ImportRepository>,
    store: Arc<dyn MediaStore>,
    mut items: Items,
    concurrency: NonZeroUsize,
    remove_imported: bool,
    summary: &mut Summary,
) -> Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    // The short name x.json can belong to both x.png and x.jpg. Keep it
    // until all readers have finished and every file using it succeeded.
    let mut shared_sidecars = HashMap::new();
    loop {
        while tasks.len() < concurrency.get() {
            let Some(item) = items.next(summary) else {
                break;
            };
            let db = Arc::clone(&db);
            let store = Arc::clone(&store);
            let context = crate::session::CURRENT.try_with(Arc::clone).ok();
            tasks.spawn(async move {
                let work = import_file(db.as_ref(), store.as_ref(), &item);
                let result = match context {
                    Some(s) => crate::session::CURRENT.scope(s, work).await,
                    None => work.await,
                };
                (item, result)
            });
        }
        let Some(joined) = tasks.join_next().await else {
            break;
        };
        let (item, result) = joined.context("import task panicked")?;
        let path = item.path;
        if remove_imported {
            let stored = matches!(
                result,
                Ok(ImportOutcome::Uploaded { .. } | ImportOutcome::Duplicate { .. })
            );
            if stored {
                remove_file(&path);
            }
            if let Some(sidecar) = item.sidecar {
                if sidecar == path.with_extension("json") {
                    *shared_sidecars.entry(sidecar).or_insert(true) &= stored;
                } else if stored {
                    remove_file(&sidecar);
                }
            }
        }
        summary.record(&path, result);
    }
    for (sidecar, stored) in shared_sidecars {
        if stored {
            remove_file(&sidecar);
        }
    }

    summary.finish()
}

async fn import_file(
    db: &dyn ImportRepository,
    store: &dyn MediaStore,
    item: &WorkItem,
) -> Result<ImportOutcome> {
    let image = ImportImage::file(&item.path, item.entry.source_url.clone())?;
    import::import_image(db, store, &item.entry.post, image).await
}

fn remove_file(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        report_error!("could not remove {}: {error}", path.display());
    }
}

// Keep only paths in the queue. Read each sidecar when an import slot opens.
fn items_from_sidecars(dir: &Path, summary: &mut Summary) -> Result<Items> {
    let mut paths = walk(dir, |_| true)?;
    paths.retain(|path| {
        if path.extension().is_some_and(|e| e == "json") {
            return false;
        }
        if !is_image(path) {
            summary.skipped_non_image += 1;
            return false;
        }
        true
    });
    Ok(Items::Sidecars(paths.into_iter()))
}

/// Match `x.png.json` (gallery-dl's --write-metadata naming) or `x.json`.
fn read_sidecar(path: PathBuf, summary: &mut Summary) -> Option<WorkItem> {
    let mut with_ext = path.clone().into_os_string();
    with_ext.push(".json");
    let candidates = [PathBuf::from(with_ext), path.with_extension("json")];
    let Some(sidecar) = candidates.into_iter().find(|p| p.is_file()) else {
        summary.no_metadata += 1;
        report_error!("no_metadata path={}", path.display());
        return None;
    };
    let parsed = std::fs::File::open(&sidecar)
        .map_err(anyhow::Error::from)
        .and_then(|file| Ok(serde_json::from_reader::<_, Value>(BufReader::new(file))?))
        .and_then(|kw| metadata::parse(&kw));
    match parsed {
        Ok(entry) => Some(WorkItem {
            path,
            sidecar: Some(sidecar),
            entry,
        }),
        Err(error) => {
            summary.no_metadata += 1;
            report_error!("bad_metadata path={} error={error:#}", sidecar.display());
            None
        }
    }
}

/// Read one message at a time. Keep only matched metadata, and still validate
/// the entire dump before performing any uploads or deleting staged files.
fn items_from_dump(dir: &Path, input: impl Read, summary: &mut Summary) -> Result<Vec<WorkItem>> {
    let files = walk(dir, |_| true)?
        .into_iter()
        .filter_map(|p| Some((p.file_name()?.to_str()?.to_owned(), p)))
        .collect();
    let mut decoder = serde_json::Deserializer::from_reader(input);
    let items = decoder
        .deserialize_seq(Dump { files, summary })
        .context("Failed to parse gallery-dl JSON")?;
    decoder.end().context("Failed to parse gallery-dl JSON")?;
    Ok(items)
}

struct Dump<'a> {
    files: HashMap<String, PathBuf>,
    summary: &'a mut Summary,
}

impl<'de> Visitor<'de> for Dump<'_> {
    type Value = Vec<WorkItem>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an array of gallery-dl messages")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut messages: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(message) = messages.next_element::<Value>()? {
            let Some([kind, url, kwdict]) = message.as_array().map(Vec::as_slice) else {
                continue;
            };
            if kind.as_i64() != Some(3) {
                continue;
            }
            let (Some(stem), Some(ext)) = (
                metadata::disk_stem(kwdict),
                kwdict.get("extension").and_then(Value::as_str),
            ) else {
                continue;
            };
            let Some(path) = self.files.get(&format!("{stem}.{ext}")) else {
                continue;
            };
            if !is_image(path) {
                self.summary.skipped_non_image += 1;
                continue;
            }
            match metadata::parse(kwdict) {
                Ok(mut entry) => {
                    entry.source_url = entry.source_url.or_else(|| url.as_str().map(str::to_owned));
                    items.push(WorkItem {
                        path: path.clone(),
                        sidecar: None,
                        entry,
                    });
                }
                Err(error) => {
                    self.summary.no_metadata += 1;
                    report_error!("bad_metadata file={} error={error:#}", path.display());
                }
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "sqlite")]
    use fulgorart_db::Db;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fulgorart-gdl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn kwdict(id: u64) -> Value {
        json!({"category": "pixiv", "id": id, "filename": format!("{id}-abc_p0"),
               "hash": "abc", "extension": "png", "url": format!("https://images.example.invalid/{id}_p0.png")})
    }

    #[test]
    fn concurrency_defaults_to_one_and_rejects_zero() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from(["cli", "import", "gallery-dl", "dir"]).unwrap();
        let crate::Commands::Import(crate::ImportCommand::GalleryDl(args)) = cli.command else {
            panic!()
        };
        assert_eq!(args.concurrency.get(), 1);
        assert!(crate::Cli::try_parse_from([
            "cli",
            "import",
            "gallery-dl",
            "--concurrency",
            "0",
            "dir"
        ])
        .is_err());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn uploads_overlap_and_duplicates_only_upload_once() {
        struct Store(tokio::sync::Barrier);

        #[async_trait::async_trait]
        impl MediaStore for Store {
            async fn upload_with_thumbnail(
                &self,
                _: &fulgorart_core::repository::Upload,
                _: crate::import::Media,
            ) -> Result<()> {
                // Neither upload can finish until both distinct images reach storage.
                self.0.wait().await;
                Ok(())
            }
        }

        let dir = temp_dir("parallel");
        for (id, width) in [(1, 4), (2, 5), (3, 4), (4, 4)] {
            image::RgbImage::new(width, 3)
                .save(dir.join(format!("{id}.png")))
                .unwrap();
            std::fs::write(dir.join(format!("{id}.png.json")), kwdict(id).to_string()).unwrap();
        }
        let mut summary = Summary::default();
        let items = items_from_sidecars(&dir, &mut summary).unwrap();
        let db = Db::connect(&dir.join("test.db")).await.unwrap();
        let store = Arc::new(Store(tokio::sync::Barrier::new(2)));
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            import_items(
                Arc::new(db.clone()),
                store,
                items,
                NonZeroUsize::new(2).unwrap(),
                true,
                &mut summary,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((summary.uploaded, summary.duplicates), (2, 2));
        assert_eq!(db.get_pending_tag_jobs(10).await.unwrap().len(), 2);
        assert!(!dir.join("4.png.json").exists());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn repeated_cover_uses_its_later_position() -> Result<()> {
        struct Store;

        #[async_trait::async_trait]
        impl MediaStore for Store {
            async fn upload_with_thumbnail(
                &self,
                _: &fulgorart_core::repository::Upload,
                _: crate::import::Media,
            ) -> Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir()?;
        let stage = dir.path().join("stage");
        std::fs::create_dir(&stage)?;
        for (index, width) in [(0, 4), (1, 5), (2, 4), (3, 6)] {
            image::RgbImage::new(width, 3).save(stage.join(format!("1_{index}.png")))?;
            std::fs::write(
                stage.join(format!("1_{index}.png.json")),
                json!({"category": "fanbox", "id": 1, "num": index}).to_string(),
            )?;
        }
        let mut summary = Summary::default();
        let items = items_from_sidecars(&stage, &mut summary)?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        import_items(
            Arc::new(db.clone()),
            Arc::new(Store),
            items,
            NonZeroUsize::MIN,
            false,
            &mut summary,
        )
        .await?;
        assert_eq!((summary.uploaded, summary.duplicates), (3, 1));
        let filter = fulgorart_db::GalleryFilter::default();
        let cover = db.gallery_groups(&filter, 10, 0).await?.remove(0);
        let post = db
            .gallery_post(&filter, cover.asset.post_id.unwrap())
            .await?;
        assert_eq!(
            post.iter().map(|row| row.asset.width).collect::<Vec<_>>(),
            [Some(5), Some(4), Some(6)]
        );
        assert_eq!(cover.asset.id, post[0].asset.id);
        assert_eq!(
            db.gallery_neighbors(&filter, post[1].asset.id).await?,
            Some((Some(post[0].asset.id), Some(post[2].asset.id)))
        );

        // Replaying the sidecars must skip both positions of a purged asset,
        // even when the extractor did not provide an expected media count.
        let repeated = post[1].asset.id;
        db.set_trashed(repeated, true).await?;
        assert!(db.empty_trash(&[repeated]).await?);
        let mut retry = Summary::default();
        let items = items_from_sidecars(&stage, &mut retry)?;
        import_items(
            Arc::new(db),
            Arc::new(Store),
            items,
            NonZeroUsize::MIN,
            false,
            &mut retry,
        )
        .await?;
        assert_eq!((retry.uploaded, retry.duplicates), (0, 4));
        Ok(())
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn busy_upload_preserves_input_and_sidecar_for_retry() -> Result<()> {
        use fulgorart_core::repository::{ImportCheck, UploadClaim, UploadRequest};
        use sha2::Digest;
        let dir = tempfile::tempdir()?;
        let stage = dir.path().join("stage");
        std::fs::create_dir(&stage)?;
        let path = stage.join("1.png");
        let sidecar = stage.join("1.png.json");
        image::RgbImage::new(4, 3).save(&path)?;
        std::fs::write(&sidecar, kwdict(1).to_string())?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let bytes = std::fs::read(&path)?;
        let request = UploadRequest {
            check: ImportCheck {
                post: metadata::parse(&kwdict(1))?.post,
                sha256: hex::encode(sha2::Sha256::digest(&bytes)),
            },
            filename: "1".into(),
            width: 4,
            height: 3,
            file_size: bytes.len() as i64,
            content_type: "image/png".into(),
            source_url: None,
        };
        let UploadClaim::Owned(first) = db.claim_upload(request).await? else {
            panic!()
        };
        for busy in [true, false] {
            let mut summary = Summary::default();
            let items = items_from_sidecars(&stage, &mut summary)?;
            let result = import_items(
                Arc::new(db.clone()),
                Arc::new(None),
                items,
                NonZeroUsize::MIN,
                true,
                &mut summary,
            )
            .await;
            assert_eq!(result.is_err(), busy);
            assert_eq!(path.exists(), busy);
            assert_eq!(sidecar.exists(), busy);
            if busy {
                db.complete_upload(first.lease.clone()).await?;
            } else {
                assert_eq!(summary.duplicates, 1);
            }
        }
        Ok(())
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn lazy_sidecars_survive_until_all_sibling_images_are_stored() -> Result<()> {
        struct Store;
        #[async_trait::async_trait]
        impl MediaStore for Store {
            async fn upload_with_thumbnail(
                &self,
                _: &fulgorart_core::repository::Upload,
                _: crate::import::Media,
            ) -> Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir()?;
        let stage = dir.path().join("stage");
        std::fs::create_dir(&stage)?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let original = image::RgbImage::new(3, 4);
        original.save(stage.join("1.jpg"))?;
        original.save(stage.join("1.png"))?;
        std::fs::write(stage.join("1.json"), kwdict(1).to_string())?;
        original.save(stage.join("2.jpg"))?;
        std::fs::write(stage.join("2.png"), b"broken")?;
        std::fs::write(stage.join("2.json"), kwdict(2).to_string())?;

        let mut summary = Summary::default();
        let items = items_from_sidecars(&stage, &mut summary)?;
        let result = import_items(
            Arc::new(db.clone()),
            Arc::new(Store),
            items,
            NonZeroUsize::MIN,
            true,
            &mut summary,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(
            (summary.uploaded, summary.duplicates, summary.no_metadata),
            (2, 1, 0)
        );
        assert!(!stage.join("1.json").exists());
        assert!(!stage.join("2.jpg").exists());
        assert!(stage.join("2.png").exists() && stage.join("2.json").exists());
        Ok(())
    }

    #[test]
    fn sidecar_mode_pairs_images_with_metadata() {
        let dir = temp_dir("sidecar");
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("1_p0.png"), b"img").unwrap();
        std::fs::write(dir.join("1_p0.png.json"), kwdict(1).to_string()).unwrap();
        std::fs::write(dir.join("sub/2_p0.png"), b"img").unwrap();
        std::fs::write(dir.join("sub/2_p0.json"), kwdict(2).to_string()).unwrap(); // `x.json` naming
        std::fs::write(dir.join("3_p0.png"), b"img").unwrap(); // no sidecar
        std::fs::write(dir.join("4.zip"), b"zip").unwrap();
        std::fs::write(dir.join("5_p0.png"), b"img").unwrap();
        std::fs::write(dir.join("5_p0.png.json"), "{\"id\": 5}").unwrap(); // no category

        let mut summary = Summary::default();
        let mut queue = items_from_sidecars(&dir, &mut summary).unwrap();
        assert_eq!(summary.no_metadata, 0, "sidecars are read on demand");
        let items: Vec<_> = std::iter::from_fn(|| queue.next(&mut summary)).collect();
        let ids: Vec<&str> = items
            .iter()
            .map(|i| i.entry.post.source_post_id.as_str())
            .collect();
        assert_eq!(ids, ["1", "2"]);
        assert!(items.iter().all(|i| i.sidecar.is_some()));
        assert_eq!((summary.no_metadata, summary.skipped_non_image), (2, 1));
    }

    #[test]
    fn dump_mode_matches_type3_entries_to_files() {
        let dir = temp_dir("dump");
        std::fs::write(dir.join("1_p0.png"), b"img").unwrap();
        let dump = json!([
            [2, {"category": "pixiv", "id": 1}],
            [3, "https://images.example.invalid/1_p0.png", kwdict(1)],
            [3, "https://images.example.invalid/9_p0.png", kwdict(9)] // not downloaded
        ]);
        let mut summary = Summary::default();
        let items = items_from_dump(&dir, dump.to_string().as_bytes(), &mut summary).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, dir.join("1_p0.png"));
        assert!(items[0].sidecar.is_none());
        let bad = format!("{dump} trailing garbage");
        assert!(items_from_dump(&dir, bad.as_bytes(), &mut summary).is_err());
    }
}
