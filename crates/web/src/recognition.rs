use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Html,
    Json,
};
use fulgorart_db::recognition::{valid_name, Results, WorkerImage};
use minijinja::context;
use serde::Deserialize;

use crate::{index, render_template, AppState};

pub fn internal(error: impl std::fmt::Debug) -> StatusCode {
    tracing::error!(?error, "Recognition request failed");
    StatusCode::INTERNAL_SERVER_ERROR
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Page {
    after: i64,
    references: bool,
    metadata: bool,
}

// Worker routes require the gallery's Basic auth even on a private network.
// Never put the long-lived R2 credentials on the desktop.
fn require_worker_auth(state: &AppState) -> Result<(), StatusCode> {
    match &state.config.password {
        Some(password) if !password.is_empty() => Ok(()),
        _ => Err(StatusCode::FORBIDDEN),
    }
}

pub async fn manifest(
    State(state): State<AppState>,
    Query(page): Query<Page>,
) -> Result<Json<Vec<WorkerImage>>, StatusCode> {
    require_worker_auth(&state)?;
    state
        .db
        .worker_page(page.after, page.references, page.metadata)
        .await
        .map(Json)
        .map_err(internal)
}

pub async fn original(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<String>, StatusCode> {
    require_worker_auth(&state)?;
    let asset = state
        .db
        .get_image_asset_by_id(id)
        .await
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    // Sign on demand. A backfill must not populate the UI URL cache with every original.
    state
        .storage
        .r2()
        .map_err(|_| StatusCode::NOT_IMPLEMENTED)?
        .presigned_object_url(
            &fulgorart_storage::original_key(&asset.s3_key_base),
            Duration::from_secs(300),
            &asset.content_type,
            "image",
        )
        .await
        .map(Json)
        .map_err(internal)
}

pub async fn results(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(batch): Json<Results>,
) -> Result<StatusCode, StatusCode> {
    require_worker_auth(&state)?;
    if !batch.valid() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    state.db.save_results(id, &batch).await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Reference {
    name: String,
}

pub async fn set_reference(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Reference>,
) -> Result<StatusCode, StatusCode> {
    let name = body.name.trim();
    if !valid_name(name) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    state
        .db
        .set_reference(id, Some(name))
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_reference(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, StatusCode> {
    state.db.set_reference(id, None).await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Decision {
    accept: bool,
}

pub async fn decide(
    State(state): State<AppState>,
    Path((image, tag)): Path<(i64, i64)>,
    Json(body): Json<Decision>,
) -> Result<StatusCode, StatusCode> {
    if state
        .db
        .decide(image, tag, body.accept)
        .await
        .map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::CONFLICT)
    }
}

pub async fn review(
    headers: axum::http::HeaderMap,
    State(state): State<AppState>,
    Query(page): Query<Page>,
) -> Result<Html<String>, StatusCode> {
    let mut images = state
        .db
        .review_page(page.after, page.references, index::rating_limit(&headers))
        .await
        .map_err(internal)?;
    let next = (images.len() > 24).then(|| images[23].asset.id);
    images.truncate(24);
    let mut items = vec![];
    for card in index::cards(
        &state,
        &images,
        index::cookie(&headers, "fa-blur") == "1",
        false,
    )
    .await
    {
        let reference = state.db.reference(card.id).await.map_err(internal)?;
        let suggestions = state.db.suggestions(card.id).await.map_err(internal)?;

        items.push(context! { card, reference, suggestions });
    }
    render_template(
        "review.html",
        context! { items, next, references => page.references },
    )
    .await
    .map(Html)
    .map_err(internal)
}
