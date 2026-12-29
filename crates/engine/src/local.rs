//! Import local files with command-line metadata and leave the originals in place.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Args as ClapArgs;
use fulgorart_core::repository::ImportRepository;

use crate::import::files::{is_image, walk, Summary};
use crate::import::{import_local_file, video, ImportAuthor, ImportPost, MediaStore};

#[derive(Debug, ClapArgs, serde::Deserialize)]
pub struct Args {
    /// Image, video or directory to scan recursively. Videos require FFmpeg and use manual tags
    path: PathBuf,

    /// Source site or collection
    #[arg(long, default_value = "local", value_parser = source_type)]
    source_type: String,

    /// Group all inputs under this post ID (defaults to each file's SHA-256)
    #[arg(long, visible_alias = "post-id", value_parser = non_blank)]
    source_post_id: Option<String>,

    /// Original post URL (defaults to <source-type>:<post-id>)
    #[arg(long, visible_alias = "post-url", value_parser = non_blank)]
    source_post_url: Option<String>,

    /// Author's display name
    #[arg(long, visible_alias = "author", value_parser = non_blank)]
    author_name: Option<String>,

    /// Author ID on this source (defaults to the author name, if supplied)
    #[arg(long, value_parser = non_blank)]
    author_id: Option<String>,

    /// Post title
    #[arg(long)]
    title: Option<String>,

    /// Post caption
    #[arg(long)]
    caption: Option<String>,
}

fn non_blank(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("expected a non-empty value".into());
    }
    Ok(value.to_owned())
}

fn source_type(value: &str) -> Result<String, String> {
    let value = non_blank(value)?;
    // The source also forms the first component of the R2 key.
    if matches!(value.as_str(), "." | "..") || value.contains(['/', '\\']) {
        return Err("source type must be a single name".into());
    }
    Ok(value)
}

impl Args {
    fn post(&self, sha256: &str) -> ImportPost {
        let id = self.source_post_id.as_deref().unwrap_or(sha256);
        let author = self
            .author_id
            .as_ref()
            .or(self.author_name.as_ref())
            .map(|id| ImportAuthor {
                source_author_id: id.clone(),
                name: self.author_name.clone(),
                ..Default::default()
            });
        ImportPost {
            source_type: self.source_type.clone(),
            source_post_id: id.to_owned(),
            source_post_url: self
                .source_post_url
                .clone()
                .unwrap_or_else(|| format!("{}:{id}", self.source_type)),
            author,
            title: self.title.clone(),
            caption: self.caption.clone(),
            ..Default::default()
        }
    }
}

fn inputs(path: &Path, summary: &mut Summary) -> Result<Vec<PathBuf>> {
    let meta = path
        .metadata()
        .with_context(|| format!("inspect {}", path.display()))?;
    if meta.is_file() {
        // A single explicit file can be extensionless. The importer checks its bytes.
        return Ok(vec![path.to_owned()]);
    }
    if !meta.is_dir() {
        bail!("expected a file or directory at {}", path.display());
    }

    let mut files = walk(path, |kind| kind.is_file())?;
    let total = files.len();
    files.retain(|file| is_image(file) || video::has_video_extension(file));
    summary.skipped_non_image = total - files.len();
    if files.is_empty() {
        bail!("no supported images or videos found in {}", path.display());
    }
    Ok(files)
}

pub async fn run(args: Args) -> Result<()> {
    source_type(&args.source_type).map_err(anyhow::Error::msg)?;
    let mut summary = Summary::default();
    let files = inputs(&args.path, &mut summary)?;
    let backend = crate::backend::connect(false).await?;
    import_files(
        &args,
        files,
        backend.repo.as_ref(),
        &backend.storage,
        &mut summary,
    )
    .await
}

async fn import_files(
    args: &Args,
    files: Vec<PathBuf>,
    db: &dyn ImportRepository,
    store: &dyn MediaStore,
    summary: &mut Summary,
) -> Result<()> {
    for path in files {
        let result = import_local_file(db, store, &path, |sha256| args.post(sha256)).await;
        summary.record(&path, result);
    }
    summary.finish()
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::import::{Media, Original};
    use crate::{Cli, Commands, ImportCommand};
    use clap::Parser;
    use fulgorart_core::repository::Upload;
    use fulgorart_db::Db;
    use std::fs;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Store(Mutex<Vec<Media>>);

    #[async_trait::async_trait]
    impl MediaStore for Store {
        async fn upload_with_thumbnail(&self, _: &Upload, media: Media) -> Result<()> {
            self.0.lock().unwrap().push(media);
            Ok(())
        }
    }

    async fn import(db: &Db, store: &Store, path: &Path, flags: &[&str]) -> Result<Summary> {
        let command = ["cli", "import", "local", path.to_str().unwrap()];
        let cli = Cli::try_parse_from(command.iter().chain(flags))?;
        let Commands::Import(ImportCommand::Local(args)) = cli.command else {
            panic!()
        };
        let mut summary = Summary::default();
        let paths = inputs(&args.path, &mut summary)?;
        import_files(&args, paths, db, store, &mut summary).await?;
        Ok(summary)
    }

    #[tokio::test]
    async fn extensionless_file_uses_content_id_and_deduplicates_after_rename() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("image");
        image::RgbImage::new(3, 2).save_with_format(&path, image::ImageFormat::Png)?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let store = Store::default();

        assert_eq!(import(&db, &store, &path, &[]).await?.uploaded, 1);
        assert!(matches!(
            &store.0.lock().unwrap()[0].original,
            Original::ImageFile(original) if original == &path
        ));
        let renamed = dir.path().join("other.png");
        fs::rename(&path, &renamed)?;
        assert_eq!(import(&db, &store, &renamed, &[]).await?.duplicates, 1);
        assert!(renamed.exists());
        assert_eq!(store.0.lock().unwrap().len(), 1);
        assert_eq!(db.get_pending_tag_jobs(10).await?.len(), 1);
        let asset = db.list_image_assets(1, 10).await?.pop().unwrap();
        let post = db.get_post_by_id(asset.post_id.unwrap()).await?.unwrap();
        assert_eq!(post.source_type, "local");
        assert_eq!(post.source_post_id, asset.sha256);
        assert_eq!(post.source_post_url, format!("local:{}", asset.sha256));
        assert_eq!(asset.filename.as_deref(), Some("image"));
        assert!(asset.source_url.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn directory_shares_explicit_post_and_preserves_same_named_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let images = dir.path().join("images");
        fs::create_dir_all(images.join("nested"))?;
        image::RgbImage::new(2, 3).save(images.join("cover.PNG"))?;
        image::RgbImage::new(3, 3).save(images.join("nested/cover.png"))?;
        fs::write(images.join("cover.PNG.json"), "ignored")?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let store = Store::default();
        let flags = [
            "--source-type",
            "pixiv",
            "--source-post-id",
            "42",
            "--source-post-url",
            "https://www.pixiv.net/artworks/42",
            "--author-id",
            "7",
            "--author-name",
            "Alice",
            "--title",
            "Sketches",
            "--caption",
            "Two pages",
        ];
        let result = import(&db, &store, &images, &flags).await?;
        assert_eq!((result.uploaded, result.skipped_non_image), (2, 1));
        let post = db.get_post_by_source("pixiv", "42").await?.unwrap();
        assert_eq!(post.source_post_url, "https://www.pixiv.net/artworks/42");
        assert_eq!(post.title.as_deref(), Some("Sketches"));
        assert_eq!(post.caption.as_deref(), Some("Two pages"));
        let assets = db.list_image_assets(1, 10).await?;
        assert_eq!(assets.len(), 2);
        assert_ne!(assets[0].s3_key_base, assets[1].s3_key_base);
        for asset in assets {
            assert_eq!(asset.post_id, Some(post.id));
            assert_eq!(asset.filename.as_deref(), Some("cover"));
            let (_, meta) = db.image_metadata(asset.id, false).await?.unwrap();
            assert_eq!(meta.artist.as_deref(), Some("Alice"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_bad_input_but_imports_remaining_images() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let store = Store::default();
        let images = dir.path().join("images");
        assert!(import(&db, &store, &images, &[]).await.is_err());
        fs::create_dir(&images)?;
        assert!(import(&db, &store, &images, &[]).await.is_err());
        fs::write(images.join("bad.png"), b"broken")?;
        image::RgbImage::new(2, 2).save(images.join("good.png"))?;
        assert!(import(&db, &store, &images, &[]).await.is_err());
        assert!(images.join("bad.png").exists());
        assert!(images.join("good.png").exists());
        assert_eq!(store.0.lock().unwrap().len(), 1);
        assert_eq!(db.get_pending_tag_jobs(10).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn mixed_directory_generates_a_looping_gif_and_only_queues_the_image() -> Result<()> {
        use image::AnimationDecoder;
        use sha2::Digest;

        let dir = tempfile::tempdir()?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let store = Store::default();
        let media = dir.path().join("media");
        fs::create_dir_all(media.join("nested"))?;
        let path = media.join("nested/test clip.MP4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=384x216:rate=12:duration=1",
                "-c:v",
                "mpeg4",
            ])
            .arg(&path)
            .status()?;
        assert!(status.success());
        image::RgbImage::new(4, 3).save(media.join("still.png"))?;
        let flags = ["--author", "Ada", "--post-id", "album"];
        let summary = import(&db, &store, &media, &flags).await?;
        assert_eq!(summary.uploaded, 2);
        let assets = db.list_image_assets(1, 10).await?;
        let movie = assets
            .iter()
            .find(|a| a.content_type == "video/mp4")
            .unwrap();
        let still = assets
            .iter()
            .find(|a| a.content_type == "image/png")
            .unwrap();
        assert_eq!(movie.post_id, still.post_id);
        assert_eq!((movie.width, movie.height), (Some(384), Some(216)));
        let original = fs::read(&path)?;
        assert_eq!(movie.file_size, Some(original.len() as i64));
        assert_eq!(movie.sha256, hex::encode(sha2::Sha256::digest(&original)));
        let (_, meta) = db.image_metadata(movie.id, false).await?.unwrap();
        assert_eq!(meta.artist.as_deref(), Some("Ada"));
        assert!(meta.status.is_none());
        let jobs = db.get_pending_tag_jobs_with_keys(10).await?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].image_id, still.id);
        assert!(db.ensure_tag_job(movie.id).await.is_err());

        let tag = db.get_or_create_tag("motion", None).await?;
        db.add_manual_tag(movie.id, tag.id).await?;
        assert_eq!(import(&db, &store, &path, &flags).await?.duplicates, 1);
        assert_eq!(db.image_tag_details(movie.id).await?[0].source, "manual");
        assert_eq!(db.get_pending_tag_jobs(10).await?.len(), 1);
        let uploads = store.0.lock().unwrap();
        assert_eq!(uploads.len(), 2);
        let gif = uploads
            .iter()
            .find_map(|media| match &media.original {
                Original::Video(original) => {
                    assert_eq!(original, &path);
                    Some(&media.preview.thumbnail)
                }
                _ => None,
            })
            .unwrap();
        assert!(gif.windows(11).any(|s| s == b"NETSCAPE2.0"));
        let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(gif))?
            .into_frames()
            .collect_frames()?;
        assert!((2..=24).contains(&frames.len()));
        assert_eq!(frames[0].buffer().dimensions(), (320, 180));
        assert_ne!(frames[0].buffer(), frames.last().unwrap().buffer());
        Ok(())
    }

    #[tokio::test]
    async fn invalid_video_does_not_claim_an_asset_or_upload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::connect(&dir.path().join("test.db")).await?;
        let store = Store::default();
        let path = dir.path().join("broken.webm");
        fs::write(&path, b"not a video")?;
        assert!(import(&db, &store, &path, &[]).await.is_err());
        assert!(db.list_image_assets(1, 10).await?.is_empty());
        assert!(db.get_pending_tag_jobs(10).await?.is_empty());
        assert!(store.0.lock().unwrap().is_empty());
        assert!(path.exists());
        Ok(())
    }

    #[test]
    fn rejects_blank_ids_and_path_like_sources() {
        for (flag, value) in [
            ("--post-id", " "),
            ("--author-id", ""),
            ("--source-type", "../x"),
        ] {
            assert!(Cli::try_parse_from(["cli", "import", "local", "file", flag, value]).is_err());
        }
    }
}
