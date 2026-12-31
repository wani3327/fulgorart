//! APIs used by remote CLI and desktop recognition workers.
use super::*;

mod worker;

pub(super) fn routes() -> anyhow::Result<Router<AppState>> {
    worker::routes()
}

pub(super) fn recognition_routes() -> Router<AppState> {
    Router::new()
        .route("/api/worker/images", get(recognition::manifest))
        .route(
            "/api/worker/images/:id/original",
            get(recognition::original),
        )
        .route("/api/worker/images/:id/results", post(recognition::results))
}
