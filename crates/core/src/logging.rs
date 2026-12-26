//! All local workers append complete events to one file. Lock a stable
//! sibling file so rotation cannot strand other processes on the old inode.
use crate::config;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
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
        retention: Duration::from_secs(
            u64::from(config.logging.retention_days.map_or(7, |v| v.get())) * 86400,
        ),
        root,
    };
    writer.append(&[]).context("Open fulgorart.log")?;
    tracing_subscriber::registry()
        .with(filter())
        // CLI progress already has a stable stdout/stderr representation.
        .with(tracing_subscriber::fmt::layer().with_filter(filter_fn(|m| m.target() != "progress")))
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
    retention: Duration,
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
            && (modified.date_naive() < now.date_naive()
                || meta.len() + buf.len() as u64 + self.worker.len() as u64 + 3 > self.limit);
        if rotate {
            drop(file);
            let archive = dir.join(format!("fulgorart-{}.log", now.format("%Y%m%dT%H%M%S%9f")));
            fs::rename(&path, archive)?;
            file = options.open(&path)?;
        }
        if buf.is_empty() || rotate {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(stamp) = name
                    .to_str()
                    .and_then(|n| n.strip_prefix("fulgorart-"))
                    .and_then(|n| n.strip_suffix(".log"))
                else {
                    continue;
                };
                if chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S%9f").is_ok()
                    && entry.file_type()?.is_file()
                    && SystemTime::now()
                        .duration_since(entry.metadata()?.modified()?)
                        .unwrap_or_default()
                        > self.retention
                {
                    fs::remove_file(entry.path())?;
                }
            }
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
