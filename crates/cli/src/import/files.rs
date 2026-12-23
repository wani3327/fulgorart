//! Filesystem input and reporting shared by local and gallery-dl imports.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use super::{ImportImage, ImportOutcome};

/// Extensions imported as images; anything else (zip, mp4, ...) is skipped.
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp"];

pub(crate) fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Recursively list matching files, without following directory symlinks.
pub(crate) fn walk(
    dir: &Path,
    include: impl Fn(std::fs::FileType) -> bool,
) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("Failed to read directory '{}'", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else if include(kind) {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

impl ImportImage {
    pub(crate) async fn read(path: &Path, source_url: Option<String>) -> Result<Self> {
        let data = tokio::fs::read(path)
            .await
            .with_context(|| format!("read {}", path.display()))?;
        let filename = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("file name is not UTF-8")?
            .to_owned();
        Ok(Self {
            data,
            filename,
            source_url,
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Summary {
    pub(crate) uploaded: usize,
    pub(crate) duplicates: usize,
    promoted: usize,
    rejected: usize,
    failed: usize,
    pub(crate) no_metadata: usize,
    pub(crate) skipped_non_image: usize,
}

impl Summary {
    pub(crate) fn record(&mut self, path: &Path, result: Result<ImportOutcome>) {
        match result {
            Ok(ImportOutcome::Uploaded { image_id, key }) => {
                self.uploaded += 1;
                println!(
                    "uploaded path={} image_id={image_id} key={key}",
                    path.display()
                );
            }
            Ok(ImportOutcome::Duplicate {
                sha256,
                promoted: true,
            }) => {
                self.promoted += 1;
                println!("promoted path={} sha256={sha256}", path.display());
            }
            Ok(ImportOutcome::Duplicate {
                sha256,
                promoted: false,
            }) => {
                self.duplicates += 1;
                println!("skipped_duplicate path={} sha256={sha256}", path.display());
            }
            Ok(ImportOutcome::Rejected(reason)) => {
                self.rejected += 1;
                eprintln!("rejected path={} reason={reason}", path.display());
            }
            Err(error) => {
                self.failed += 1;
                eprintln!("failed path={} error={error:#}", path.display());
            }
        }
    }

    pub(crate) fn finish(&self) -> Result<()> {
        println!(
            "uploaded={} duplicates={} promoted={} rejected={} failed={} no_metadata={} skipped_non_image={}",
            self.uploaded,
            self.duplicates,
            self.promoted,
            self.rejected,
            self.failed,
            self.no_metadata,
            self.skipped_non_image
        );
        let errors = self.rejected + self.failed + self.no_metadata;
        if errors > 0 {
            bail!("{errors} file(s) were left in place after import errors. Rerun to retry failed uploads.");
        }
        Ok(())
    }
}
