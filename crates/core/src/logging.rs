//! All local workers append complete events to one file. Lock a stable
//! sibling file so rotation cannot strand other processes on the old inode.
use crate::config;
use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Utc};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use tracing_subscriber::{filter::filter_fn, prelude::*, EnvFilter};

pub fn filter() -> EnvFilter {
    EnvFilter::new(config::get().logging.level.as_deref().unwrap_or("info"))
}

pub fn init(worker: &'static str) -> Result<()> {
    let config = config::get();
    let root = config.data_dir();
    for subdir in ["logs", "locks", "tmp"] {
        let path = root.join(subdir);
        fs::create_dir_all(&path).with_context(|| format!("Create {}", path.display()))?;
    }
    let writer = Log {
        worker,
        limit: u64::from(config.logging.max_size_mib.map_or(50, |v| v.get())) * 1024 * 1024,
        root,
    };
    writer.append(&[]).context("Open fulgorart.log")?;
    tracing_subscriber::registry()
        // Keep SDK wire traces and signed URLs out of both sinks.
        .with(filter_fn(|m| {
            m.target().starts_with("fulgorart_") || m.target() == "progress"
        }))
        .with(filter())
        // CLI progress already has a stable stdout/stderr representation.
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter_fn(|m| m.target() != "progress")),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        )
        .try_init()?;
    Ok(())
}

#[derive(Clone)]
struct Log {
    root: PathBuf,
    worker: &'static str,
    limit: u64,
}

fn previous_week(modified: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    modified < now && modified.iso_week() != now.iso_week()
}

impl Log {
    fn append(&self, buf: &[u8]) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(self.root.join("locks/log.lock"))?;
        lock.lock()?;
        let dir = self.root.join("logs");
        let path = dir.join("fulgorart.log");
        let mut file = options.open(&path)?;
        let meta = file.metadata()?;
        let now = Utc::now();
        let modified: DateTime<Utc> = meta.modified()?.into();
        let rotate = meta.len() > 0
            && (previous_week(modified, now)
                || meta.len() + buf.len() as u64 + self.worker.len() as u64 + 3 > self.limit);
        if rotate {
            drop(file);
            // Workers hold log.lock here. Keep earlier archives even if the clock repeats.
            let stamp = now.format("%Y%m%dT%H%M%S%9f");
            let mut archive = dir.join(format!("fulgorart-{stamp}.log"));
            let mut suffix = 0;
            while archive.try_exists()? {
                suffix += 1;
                archive = dir.join(format!("fulgorart-{stamp}-{suffix}.log"));
            }
            fs::rename(&path, archive)?;
            file = options.open(&path)?;
        }
        if !buf.is_empty() {
            write!(file, "[{}] ", self.worker)?;
            file.write_all(buf)?;
        }
        Ok(())
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.append(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_follows_monday_utc_even_across_new_year() {
        let monday = "2024-12-30T00:00:00Z".parse().unwrap();
        let sunday = "2025-01-05T23:59:59Z".parse().unwrap();
        let next = "2025-01-06T00:00:00Z".parse().unwrap();
        assert!(!previous_week(monday, sunday));
        assert!(previous_week(sunday, next));
        assert!(!previous_week(next, sunday));
    }
}
