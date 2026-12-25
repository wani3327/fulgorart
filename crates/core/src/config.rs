//! Shared startup settings for the application binaries.
use std::env;
use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    web: Web,
    database: Database,
    storage: Storage,
    ingest: Ingest,
    tagger: Tagger,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Web {
    port: Option<NonZeroU16>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Database {
    backend: Option<String>,
    endpoint: Option<String>,
    path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Storage {
    bucket: Option<String>,
    endpoint: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Ingest {
    concurrency: Option<NonZeroUsize>,
    decode_memory_mib: Option<NonZeroU32>,
    output_dir: Option<String>,
    pixiv: Pixiv,
    x: X,
}

#[derive(Default, Deserialize)]
// The downloader owns the other fields in this table.
#[serde(default)]
struct Pixiv {
    user_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct X {
    redirect_uri: Option<String>,
    token_path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Tagger {
    batch_size: Option<NonZeroU32>,
    local_batch_size: Option<NonZeroU32>,
    general_threshold: Option<f32>,
    character_threshold: Option<f32>,
    model_path: Option<String>,
    labels_path: Option<String>,
    cloud_run: Option<serde::de::IgnoredAny>,
}

// Keep existing environment-based consumers and standalone tools compatible.
fn default_var(name: &str, value: Option<impl ToString>) -> Result<()> {
    if let Some(value) = value {
        let value = value.to_string();
        ensure!(
            !value.trim().is_empty() && !value.contains(['\0', '\n', '\r']),
            "Invalid value for {name}"
        );
        if env::var_os(name).is_none() {
            env::set_var(name, value);
        }
    }
    Ok(())
}

/// Call once from main, before starting Tokio or any other threads.
pub fn load() -> Result<()> {
    let explicit = env::var_os("FULGORART_CONFIG_DIR");
    let dir = explicit
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config"));
    let path = dir.join("config.toml");
    let secrets = dir.join("secrets.env");
    let has_config = path.try_exists()?;
    let has_secrets = secrets.try_exists()?;
    if has_secrets {
        // dotenvy's parse error includes the line, which can contain credentials.
        dotenvy::from_path(&secrets)
            .map_err(|_| anyhow::anyhow!("Cannot load {}", secrets.display()))?;
    }
    if explicit.is_none() && !has_config && !has_secrets {
        dotenvy::dotenv().ok();
        return Ok(());
    }
    if !has_config && explicit.is_none() {
        return Ok(());
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("Read {}", path.display()))?;
    // Avoid printing raw TOML lines if credentials were put in the wrong file.
    let s: Settings = toml::from_str(&text).map_err(|error| {
        let offset = error.span().map_or(0, |span| span.start);
        let line = text.as_bytes()[..offset]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        anyhow::anyhow!("Invalid setting in {} at line {line}", path.display())
    })?;
    let t = s.tagger;
    for threshold in [t.general_threshold, t.character_threshold]
        .into_iter()
        .flatten()
    {
        ensure!(
            (0.0..=1.0).contains(&threshold),
            "WD14 thresholds must be between 0 and 1"
        );
    }
    if env::var_os("FULGORART_PORT").is_none() {
        default_var("FULGORART_WEB_PORT", s.web.port)?;
    }
    if let Some(backend) = &s.database.backend {
        ensure!(
            matches!(backend.as_str(), "sqlite" | "remote"),
            "Invalid database backend"
        );
    }
    default_var("FULGORART_DB_BACKEND", s.database.backend)?;
    default_var("FULGORART_DB_ENDPOINT", s.database.endpoint)?;
    default_var("FULGORART_DB_PATH", s.database.path)?;
    default_var("FULGORART_R2_BUCKET", s.storage.bucket)?;
    default_var("FULGORART_R2_ENDPOINT", s.storage.endpoint)?;
    default_var("GDL_CONCURRENCY", s.ingest.concurrency)?;
    default_var("FULGORART_DECODE_MEMORY_MIB", s.ingest.decode_memory_mib)?;
    default_var("FULGORART_INGESTOR_OUTPUT_DIR", s.ingest.output_dir)?;
    default_var("PIXIV_USER_ID", s.ingest.pixiv.user_id)?;
    default_var("FULGORART_X_REDIRECT_URI", s.ingest.x.redirect_uri)?;
    default_var("FULGORART_X_TOKEN_PATH", s.ingest.x.token_path)?;
    if t.cloud_run.is_some() {
        eprintln!(
            "warning: [tagger.cloud_run] is deprecated and ignored. Schedule cli tag externally."
        );
    }
    default_var("TAGGER_BATCH_SIZE", t.local_batch_size.or(t.batch_size))?;
    default_var("WD14_GENERAL_THRESHOLD", t.general_threshold)?;
    default_var("WD14_CHARACTER_THRESHOLD", t.character_threshold)?;
    default_var("WD14_MODEL_PATH", t.model_path)?;
    default_var("WD14_LABELS_PATH", t.labels_path)
}

/// Also locates the default X token file without opening SQLite.
pub fn database_path() -> PathBuf {
    if let Ok(s) = std::env::var("FULGORART_DB_PATH") {
        PathBuf::from(s)
    } else if let Ok(s) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(s).join("fulgorart.db")
    } else if let Ok(s) = std::env::var("HOME") {
        PathBuf::from(s).join(".local/share/fulgorart.db")
    } else {
        PathBuf::from("./fulgorart.db")
    }
}
