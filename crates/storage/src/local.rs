use super::{carousel_key, original_key, thumbnail_key, R2Client, R2Config};
use anyhow::{ensure, Context, Result};
#[cfg(feature = "preview")]
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone)]
pub enum MediaStorage {
    Local(PathBuf),
    R2(R2Client),
}

impl MediaStorage {
    pub async fn open(settings: &fulgorart_core::config::Storage, r2: R2Config) -> Result<Self> {
        match settings.backend.as_deref().unwrap_or("r2") {
            "local" => {
                let path = settings
                    .path
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .context("local storage requires storage.path")?;
                tokio::fs::create_dir_all(path).await?;
                Ok(Self::Local(tokio::fs::canonicalize(path).await?))
            }
            "r2" => Ok(Self::R2(R2Client::new(&r2).await?)),
            value => anyhow::bail!("Unknown storage backend {value}"),
        }
    }

    pub fn location(&self) -> String {
        match self {
            Self::Local(root) => format!("local:{}", root.display()),
            Self::R2(client) => format!(
                "r2:{}/{}",
                client.endpoint_url.trim_end_matches('/'),
                client.bucket
            ),
        }
    }

    pub fn r2(&self) -> Result<&R2Client> {
        match self {
            Self::Local(_) => anyhow::bail!("Signed worker transfers require R2"),
            Self::R2(client) => Ok(client),
        }
    }

    // Only accept keys allocated by the repository. Never use an imported filename as a path.
    pub fn local_path(&self, key: &str) -> Result<PathBuf> {
        let Self::Local(root) = self else {
            anyhow::bail!("not a local library")
        };
        let parts: Vec<_> = key.split('/').collect();
        ensure!(
            parts.len() == 4 && matches!(parts[3], "original" | "thumbnail" | "carousel"),
            "Invalid media key"
        );
        let mut path = root.clone();
        for part in parts {
            ensure!(
                !matches!(part, "" | "." | "..") && !part.contains(['\\', ':', '\0']),
                "Invalid key component"
            );
            path.push(part);
            match path.symlink_metadata() {
                Ok(meta) => ensure!(!meta.is_symlink(), "Symlink in media path"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(path)
    }

    pub async fn download(&self, key: &str) -> Result<bytes::Bytes> {
        match self {
            Self::Local(_) => Ok(tokio::fs::read(self.local_path(key)?).await?.into()),
            Self::R2(r) => r.download(key).await,
        }
    }

    pub async fn exists(&self, key: &str) -> Result<bool> {
        match self {
            Self::Local(_) => Ok(self.local_path(key)?.try_exists()?),
            Self::R2(r) => match r
                .client
                .head_object()
                .bucket(&r.bucket)
                .key(key)
                .send()
                .await
            {
                Ok(_) => Ok(true),
                Err(e) if e.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(false),
                Err(e) => Err(e.into()),
            },
        }
    }

    pub async fn delete_media(&self, base: &str) -> Result<()> {
        if let Self::R2(r) = self {
            return r.delete_media(base).await;
        }
        for key in [original_key(base), thumbnail_key(base), carousel_key(base)] {
            if let Err(e) = tokio::fs::remove_file(self.local_path(&key)?).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "preview")]
    pub async fn upload_file_with_thumbnail(
        &self,
        base: &str,
        path: &Path,
        preview: super::Preview,
        digest: [u8; 32],
    ) -> Result<()> {
        match self {
            Self::R2(r) => {
                r.upload_file_with_thumbnail(base, path, preview, digest)
                    .await
            }
            Self::Local(_) => {
                let path = path.to_owned();
                self.save(
                    base,
                    move || Ok(std::fs::File::open(path)?),
                    preview,
                    digest,
                )
                .await
            }
        }
    }

    #[cfg(feature = "preview")]
    pub async fn upload_bytes_with_thumbnail(
        &self,
        base: &str,
        data: bytes::Bytes,
        preview: super::Preview,
        digest: [u8; 32],
    ) -> Result<()> {
        match self {
            Self::R2(r) => {
                r.upload_bytes_with_thumbnail(base, data, preview, digest)
                    .await
            }
            Self::Local(_) => {
                self.save(
                    base,
                    move || Ok(std::io::Cursor::new(data)),
                    preview,
                    digest,
                )
                .await
            }
        }
    }

    #[cfg(feature = "preview")]
    async fn save<R: std::io::Read>(
        &self,
        base: &str,
        open: impl FnOnce() -> Result<R> + Send + 'static,
        preview: super::Preview,
        digest: [u8; 32],
    ) -> Result<()> {
        let original = self.local_path(&original_key(base))?;
        let carousel = self.local_path(&carousel_key(base))?;
        let thumbnail = self.local_path(&thumbnail_key(base))?;
        tokio::task::spawn_blocking(move || {
            use sha2::{Digest, Sha256};
            use std::io::{Seek, Write};
            let dir = original.parent().context("Missing media directory")?;
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            std::io::copy(&mut open()?, &mut file)?;
            file.rewind()?;
            let mut hash = Sha256::new();
            std::io::copy(&mut file, &mut hash)?;
            ensure!(
                hash.finalize()[..] == digest,
                "Original changed during import"
            );
            let mut thumb = tempfile::NamedTempFile::new_in(dir)?;
            thumb.write_all(&preview.thumbnail)?;
            file.as_file().sync_all()?;
            thumb.as_file().sync_all()?;
            let extra = if let Some(bytes) = preview.carousel {
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                tmp.write_all(&bytes)?;
                tmp.as_file().sync_all()?;
                Some(tmp.persist_noclobber(&carousel)?)
            } else {
                None
            };
            if let Err(e) = thumb.persist_noclobber(&thumbnail) {
                if extra.is_some() {
                    let _ = std::fs::remove_file(&carousel);
                }
                return Err(e.into());
            }
            if let Err(e) = file.persist_noclobber(original) {
                if extra.is_some() {
                    let _ = std::fs::remove_file(carousel);
                }
                let _ = std::fs::remove_file(thumbnail);
                return Err(e.into());
            }
            Ok(())
        })
        .await?
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[tokio::test]
    async fn local_store_rejects_invalid_keys_and_changed_inputs() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = MediaStorage::Local(tmp.path().into());
        for key in [
            "../a/b/original",
            "/a/b/thumbnail",
            "x/../b/original",
            "x/a/b/secrets",
            "x/a/b\\c/original",
        ] {
            assert!(store.local_path(key).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), tmp.path().join("link"))?;
            assert!(store.local_path("link/a/b/original").is_err());
        }
        let preview = || crate::Preview {
            width: 1,
            height: 1,
            content_type: "image/png",
            thumbnail: vec![1, 2, 3],
            carousel: Some(vec![4]),
        };
        let data = bytes::Bytes::from_static(b"original");
        assert!(store
            .upload_bytes_with_thumbnail("local/a/b", data.clone(), preview(), [0; 32])
            .await
            .is_err());
        assert!(!store.exists("local/a/b/original").await?);
        let hash = Sha256::digest(&data).into();
        store
            .upload_bytes_with_thumbnail("local/a/b", data.clone(), preview(), hash)
            .await?;
        assert_eq!(store.download("local/a/b/original").await?, data);
        store.delete_media("local/a/b").await?;
        store.delete_media("local/a/b").await?;
        Ok(())
    }
}
