use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use fulgorart_db::{ImageAssetRow, TagRow, TagSuggestion};
use serde::{Deserialize, Serialize};

use crate::AppState;

#[derive(Deserialize)]
pub struct TagFilterQuery {
    page: Option<i64>,
    per_page: Option<i64>,
    include: Option<String>,
    exclude: Option<String>,
}

#[derive(Deserialize)]
pub struct AddTagRequest {
    tag: String,
}

#[derive(Serialize)]
pub struct ImageWithTags {
    #[serde(flatten)]
    asset: ImageAssetRow,
    tags: Vec<TagRow>,
}

pub async fn list_images(
    State(state): State<AppState>,
    Query(q): Query<TagFilterQuery>,
) -> Result<Json<Vec<ImageWithTags>>, StatusCode> {
    let page = q.page.unwrap_or(1);
    let per_page = q.per_page.unwrap_or(20).min(100);
    let include: Vec<String> = q
        .include
        .as_deref()
        .map(|value| value.split(',').map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_default();
    let exclude: Vec<String> = q
        .exclude
        .as_deref()
        .map(|value| value.split(',').map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_default();

    let assets = state
        .db
        .list_image_assets_by_tags(&include, &exclude, page, per_page)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let mut result = Vec::new();
    for asset in assets {
        let tags = state.db.get_image_tags(asset.id).await.unwrap_or_default();
        result.push(ImageWithTags { asset, tags });
    }
    Ok(Json(result))
}

pub async fn get_image(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<ImageWithTags>, StatusCode> {
    let asset = state
        .db
        .get_image_asset_by_id(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    let tags = state.db.get_image_tags(id).await.unwrap_or_default();
    Ok(Json(ImageWithTags { asset, tags }))
}

pub async fn add_tag(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<AddTagRequest>,
) -> Result<StatusCode, StatusCode> {
    require_active(&state, id).await?;
    let name = body.tag.trim();
    if name.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let tag = state
        .db
        .get_or_create_tag(name, None)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    state
        .db
        .add_manual_tag(id, tag.id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::CREATED)
}

pub async fn delete_tag(
    State(state): State<AppState>,
    Path((image_id, tag_id)): Path<(i64, i64)>,
) -> Result<StatusCode, StatusCode> {
    require_active(&state, image_id).await?;
    state
        .db
        .delete_image_tag(image_id, tag_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_tags(
    State(state): State<AppState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Vec<TagRow>>, StatusCode> {
    let tags = if let Some(search) = q.get("q") {
        state
            .db
            .search_tags(search)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    } else {
        state
            .db
            .list_all_tags()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    };
    Ok(Json(tags))
}

#[derive(Deserialize)]
pub struct SuggestQuery {
    q: Option<String>,
    limit: Option<i64>,
}

/// Autocomplete for the gallery search: tags matching `q`, most used first.
pub async fn suggest_tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SuggestQuery>,
) -> Result<Json<Vec<TagSuggestion>>, StatusCode> {
    let query = q.q.as_deref().unwrap_or("").trim();
    if query.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let limit = q.limit.unwrap_or(8).clamp(1, 30);
    let tags = state
        .db
        .visible_tag_suggestions(query, limit, crate::index::rating_limit(&headers))
        .await
        .map_err(|error| {
            tracing::error!(?error, "Failed to suggest tags");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(tags))
}

async fn require_active(state: &AppState, id: i64) -> Result<(), StatusCode> {
    state
        .db
        .get_image_asset_by_id(id)
        .await
        .map_err(crate::internal)?
        .map(|_| ())
        .ok_or(StatusCode::NOT_FOUND)
}

pub async fn trash_image(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, StatusCode> {
    move_image(state, id, true).await
}

pub async fn restore_image(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(()): Json<()>,
) -> Result<StatusCode, StatusCode> {
    move_image(state, id, false).await
}

async fn move_image(state: AppState, id: i64, trash: bool) -> Result<StatusCode, StatusCode> {
    if state
        .db
        .set_trashed(id, trash)
        .await
        .map_err(crate::internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}
