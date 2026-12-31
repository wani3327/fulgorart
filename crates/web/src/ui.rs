//! Browser pages and their authenticated gallery APIs.
use super::*;

pub(super) fn routes(state: AppState, workers: Router<AppState>) -> Router {
    Router::new()
        .route("/media/:id/:kind", get(local_media))
        .route("/style.css", get(get_stylesheet))
        .route("/", get(index::get_index))
        .route("/dashboard", get(get_dashboard))
        .route("/api/index/cards", get(index::get_index_cards))
        .route("/api/posts/:post_id/cards", get(index::get_post_cards))
        .route("/assets/:name", get(get_script))
        .route("/tags", get(index::directory))
        .route("/artists", get(index::directory))
        .route("/image/:id", get(viewer::image))
        .route("/review", get(recognition::review))
        .route(
            "/api/images/:id/reference",
            post(recognition::set_reference).delete(recognition::remove_reference),
        )
        .route(
            "/api/images/:id/suggestions/:tag",
            post(recognition::decide),
        )
        .route("/api/images", get(api::list_images))
        .route("/api/trash", delete(api::empty_trash))
        .route(
            "/api/images/:id",
            get(api::get_image).delete(api::trash_image),
        )
        .route("/api/images/:id/restore", post(api::restore_image))
        .route("/api/images/:id/tags", post(api::add_tag))
        .route("/api/images/:id/tags/:tag_id", delete(api::delete_tag))
        .route("/api/tags", get(api::list_tags))
        .route("/api/tags/suggest", get(api::suggest_tags))
        .layer(middleware::from_fn_with_state(state.clone(), check_auth))
        .merge(
            crate::rpc::recognition_routes()
                .layer(middleware::from_fn_with_state(state.clone(), check_auth)),
        )
        .merge(workers)
        .with_state(state)
}
