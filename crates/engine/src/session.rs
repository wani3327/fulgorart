//! Invocation-local dependencies for embedded clients. CLI callers use the
//! existing configuration file and process credentials.
use fulgorart_core::config::Config;
use fulgorart_storage::R2Config;
use std::sync::Arc;

pub struct Session {
    pub config: Config,
    pub r2: R2Config,
    pub worker_token: String,
    #[cfg(feature = "import")]
    pub x: fulgorart_ingestor::x::XAppConfig,
    pub progress: Box<dyn Fn(Event) + Send + Sync>,
}

pub enum Event {
    Progress(String),
    Error(String),
    Prediction(serde_json::Value),
    Imported(i64),
}
tokio::task_local! { pub(crate) static CURRENT: Arc<Session>; }

pub async fn execute(session: Session, command: crate::Commands) -> anyhow::Result<()> {
    CURRENT.scope(Arc::new(session), crate::run(command)).await
}

pub(crate) fn emit(event: Event) -> bool {
    CURRENT.try_with(|s| (s.progress)(event)).is_ok()
}
