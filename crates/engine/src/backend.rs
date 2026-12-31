//! Choose a backend only when a command actually needs one.
use anyhow::{bail, Result};
use fulgorart_core::repository::{ImportRepository, TagRepository};
use fulgorart_storage::MediaStorage;
use std::sync::Arc;

pub trait Repository: ImportRepository + TagRepository {}
impl<T: ImportRepository + TagRepository> Repository for T {}

pub struct Backend {
    pub repo: Arc<dyn Repository>,
    /// Remote transfers carry short-lived grants instead of bucket credentials.
    pub storage: Option<MediaStorage>,
}

pub async fn connect(_read_only: bool) -> Result<Backend> {
    let default = if cfg!(feature = "sqlite") {
        "sqlite"
    } else {
        "remote"
    };
    let session = crate::session::CURRENT.try_with(Arc::clone).ok();
    let config = match &session {
        Some(s) => &s.config,
        None => fulgorart_core::config::get(),
    };
    let backend = config.database.backend.as_deref().unwrap_or(default);
    match backend {
        #[cfg(feature = "sqlite")]
        "sqlite" => {
            use fulgorart_db::Db;
            let path = config.database_path();
            let db = if _read_only {
                Db::connect_read_only(&path).await?
            } else {
                Db::connect(&path).await?
            };
            let storage = if _read_only {
                None
            } else {
                let storage = MediaStorage::open(
                    &config.storage,
                    session.as_ref().map(|s| s.r2.clone()).unwrap_or_else(|| {
                        fulgorart_storage::R2Config::from_config(&config.storage)
                    }),
                )
                .await?;
                db.bind_storage(&storage.location()).await?;
                Some(storage)
            };
            Ok(Backend {
                repo: Arc::new(db),
                storage,
            })
        }
        #[cfg(feature = "remote")]
        "remote" => Ok(Backend {
            repo: Arc::new(match &session {
                Some(s) => crate::remote::RemoteRepository::new(
                    config.database.endpoint.as_deref().unwrap_or_default(),
                    s.worker_token.clone(),
                    None,
                )?,
                None => crate::remote::RemoteRepository::from_config(&config.database)?,
            }),
            storage: None,
        }),
        _ => bail!("database backend '{backend}' is unknown or disabled in this build"),
    }
}
