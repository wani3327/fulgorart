//! Shared startup settings for the application binaries.
use std::env;
use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub logging: Logging,
    pub web: Web,
    pub database: Database,
    pub storage: Storage,
    pub ingest: Ingest,
    pub tagger: Tagger,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    pub port: Option<NonZeroU16>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Database {
    pub backend: Option<String>,
    pub endpoint: Option<String>,
    pub path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub backend: Option<String>,
    pub path: Option<String>,
    pub bucket: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ingest {
    pub concurrency: Option<NonZeroUsize>,
    pub decode_memory_mib: Option<NonZeroU32>,
    pub output_dir: Option<String>,
    pub pixiv: Pixiv,
    pub x: X,
}

#[derive(Default, Deserialize)]
// The downloader owns the other fields in this table.
#[serde(default)]
pub struct Pixiv {
    pub user_id: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct X {
    pub redirect_uri: Option<String>,
    pub token_path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tagger {
    pub batch_size: Option<NonZeroU32>,
    pub local_batch_size: Option<NonZeroU32>,
    pub general_threshold: Option<f32>,
    pub character_threshold: Option<f32>,
    pub model_path: Option<String>,
    pub labels_path: Option<String>,
    pub cloud_run: Option<serde::de::IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logging {
    pub level: Option<String>,
    // Accept configurations from before automatic cleanup was removed.
    #[serde(rename = "retention_days")]
    _legacy_retention_days: Option<u32>,
    pub max_size_mib: Option<NonZeroU32>,
}

static CONFIG: std::sync::OnceLock<Config> = std::sync::OnceLock::new();

/// Immutable for the life of the process, including clap's dynamic defaults.
pub fn get() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

pub fn load() -> Result<()> {
    let config = read()?;
    CONFIG
        .set(config)
        .map_err(|_| anyhow::anyhow!("Configuration already initialized"))
}

impl Config {
    pub fn database_path(&self) -> PathBuf {
        if let Some(path) = &self.database.path {
            PathBuf::from(path)
        } else if let Some(dir) = env::var_os("XDG_DATA_HOME") {
            PathBuf::from(dir).join("fulgorart.db")
        } else if let Some(dir) = env::var_os("HOME") {
            PathBuf::from(dir).join(".local/share/fulgorart.db")
        } else {
            PathBuf::from("./fulgorart.db")
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.database_path()
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_owned()
    }
}

// Only installations without a TOML file use the old settings.
fn legacy() -> Result<Config> {
    let mut s = Config::default();
    fn value<T: std::str::FromStr>(key: &str) -> Result<Option<T>> {
        env::var(key)
            .ok()
            .map(|v| v.parse().map_err(|_| anyhow::anyhow!("Invalid {key}")))
            .transpose()
    }
    s.web.port = value("FULGORART_WEB_PORT")?;
    s.database.backend = value("FULGORART_DB_BACKEND")?;
    s.database.endpoint = value("FULGORART_DB_ENDPOINT")?;
    s.database.path = value("FULGORART_DB_PATH")?;
    s.storage.bucket = value("FULGORART_R2_BUCKET")?;
    s.storage.endpoint = value("FULGORART_R2_ENDPOINT")?;
    s.ingest.concurrency = value("GDL_CONCURRENCY")?;
    s.ingest.decode_memory_mib = value("FULGORART_DECODE_MEMORY_MIB")?;
    s.ingest.output_dir = value("FULGORART_INGESTOR_OUTPUT_DIR")?;
    s.ingest.pixiv.user_id = value("PIXIV_USER_ID")?;
    s.ingest.x.redirect_uri = value("FULGORART_X_REDIRECT_URI")?;
    s.ingest.x.token_path = value("FULGORART_X_TOKEN_PATH")?;
    s.tagger.local_batch_size = value("TAGGER_BATCH_SIZE")?;
    s.tagger.general_threshold = value("WD14_GENERAL_THRESHOLD")?;
    s.tagger.character_threshold = value("WD14_CHARACTER_THRESHOLD")?;
    s.tagger.model_path = value("WD14_MODEL_PATH")?;
    s.tagger.labels_path = value("WD14_LABELS_PATH")?;
    if s.web.port.is_none() {
        s.web.port = value("FULGORART_PORT")?;
    }
    s.logging.level = value("RUST_LOG")?;
    Ok(s)
}

fn read() -> Result<Config> {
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
        // Only load credentials. Never export application settings from secrets.env.
        let invalid = || anyhow::anyhow!("Cannot load {}", secrets.display());
        for pair in dotenvy::from_path_iter(&secrets).map_err(|_| invalid())? {
            let (key, value) = pair.map_err(|_| invalid())?;
            if matches!(
                key.as_str(),
                "FULGORART_WEB_PASSWORD"
                    | "FULGORART_PASSWORD"
                    | "FULGORART_R2_ACCESS_KEY_ID"
                    | "FULGORART_R2_SECRET_ACCESS_KEY"
                    | "FULGORART_X_CLIENT_ID"
                    | "FULGORART_X_CLIENT_SECRET"
                    | "PIXIV_ACCESS_TOKEN"
                    | "FULGORART_WORKER_TOKEN"
                    | "FULGORART_TRUSTED_PROXY"
                    | "FULGORART_WORKER_PROXY"
            ) && env::var_os(&key).is_none()
            {
                ensure!(
                    !value.contains('\0'),
                    "Invalid secret in {}",
                    secrets.display()
                );
                env::set_var(key, value);
            }
        }
    }
    let s = if !has_config && explicit.is_none() {
        if !has_secrets {
            dotenvy::dotenv().ok();
        }
        legacy()?
    } else {
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("Read {}", path.display()))?;
        // Avoid printing raw TOML lines if credentials were put in the wrong file.
        toml::from_str(&text).map_err(|error| {
            let offset = error.span().map_or(0, |span| span.start);
            let line = text.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            anyhow::anyhow!("Invalid setting in {} at line {line}", path.display())
        })?
    };
    if let Some(backend) = &s.database.backend {
        ensure!(
            matches!(backend.as_str(), "sqlite" | "remote"),
            "Invalid database backend"
        );
    }
    let t = &s.tagger;
    if t.cloud_run.is_some() {
        eprintln!(
            "warning: [tagger.cloud_run] is deprecated and ignored. Schedule cli tag externally."
        );
    }
    for threshold in [t.general_threshold, t.character_threshold]
        .into_iter()
        .flatten()
    {
        ensure!(
            (0.0..=1.0).contains(&threshold),
            "WD14 thresholds must be between 0 and 1"
        );
    }
    for field in [
        &s.database.endpoint,
        &s.database.path,
        &s.storage.bucket,
        &s.storage.endpoint,
        &s.ingest.output_dir,
        &s.ingest.pixiv.user_id,
        &s.ingest.x.redirect_uri,
        &s.ingest.x.token_path,
        &t.model_path,
        &t.labels_path,
        &s.logging.level,
    ]
    .into_iter()
    .flatten()
    {
        ensure!(
            !field.trim().is_empty() && !field.contains(['\0', '\n', '\r']),
            "Invalid configuration string"
        );
    }
    if let Some(filter) = &s.logging.level {
        if has_config {
            filter
                .parse::<tracing_subscriber::filter::LevelFilter>()
                .context("Invalid logging.level")?;
        } else {
            tracing_subscriber::EnvFilter::try_new(filter).context("Invalid RUST_LOG")?;
        }
    }
    Ok(s)
}
