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

/// A nonempty list confirms the exact Trash contents shown to the user.
/// An empty list retries storage cleanup only, even if new items were trashed.
pub async fn empty_trash(
    State(state): State<AppState>,
    Json(ids): Json<Vec<i64>>,
) -> Result<StatusCode, StatusCode> {
    if !ids.is_empty() && !state.db.empty_trash(&ids).await.map_err(crate::internal)? {
        return Err(StatusCode::CONFLICT);
    }

    let keys = state
        .db
        .pending_trash_deletes()
        .await
        .map_err(crate::internal)?;
    let mut failed = false;
    for batch in keys.chunks(4) {
        let mut tasks = tokio::task::JoinSet::new();
        for key in batch {
            let state = state.clone();
            let key = key.clone();
            tasks.spawn(async move {
                state.storage.delete_media(&key).await?;
                let mut cache = state.presigned_urls.write().await;
                cache.remove(&fulgorart_storage::original_key(&key));
                cache.remove(&fulgorart_storage::carousel_key(&key));
                cache.remove(&fulgorart_storage::thumbnail_key(&key));
                drop(cache);
                state.db.finish_trash_delete(&key).await
            });
        }
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result.map_err(crate::internal)? {
                tracing::warn!(?error, "Trash cleanup pending");
                failed = true;
            }
        }
    }
    if failed {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::delete, Router};
    use fulgorart_storage::{R2Client, R2Config};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn empty_trash_retries_partial_r2_failure_without_deleting_new_trash(
    ) -> anyhow::Result<()> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let r2 = Router::new().route(
            "/bucket/*key",
            delete(move |Path(key): Path<String>| {
                let captured = captured.clone();
                async move {
                    let mut log = captured.lock().unwrap();
                    log.push(key);
                    if log.len() == 2 {
                        StatusCode::FORBIDDEN
                    } else {
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, r2).await.unwrap() });

        let mut state = crate::tests::test_state().await;
        state.storage = fulgorart_storage::MediaStorage::R2(
            R2Client::new(&R2Config {
                bucket: "bucket".into(),
                endpoint,
                access_key_id: "id".into(),
                secret_access_key: "secret".into(),
            })
            .await?,
        );
        let db = &state.db;
        let first = db
            .insert_image_asset(None, "a", "video", None, None, None, "video/mp4", None)
            .await?;
        let second = db
            .insert_image_asset(None, "b", "live", None, None, None, "image/png", None)
            .await?;
        db.set_trashed(first.id, true).await?;
        let purge = |ids| empty_trash(State(state.clone()), Json(ids));
        assert_eq!(purge(vec![second.id]).await, Err(StatusCode::CONFLICT));
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(purge(vec![first.id]).await, Err(StatusCode::BAD_GATEWAY));
        assert_eq!(db.pending_trash_deletes().await?, ["video"]);
        assert!(db.trash_ids().await?.is_empty());
        db.set_trashed(second.id, true).await?;
        assert_eq!(purge(vec![]).await, Ok(StatusCode::NO_CONTENT));
        assert_eq!(db.trash_ids().await?, [second.id]);
        assert!(db.pending_trash_deletes().await?.is_empty());
        assert_eq!(
            *requests.lock().unwrap(),
            [
                "video/original",
                "video/thumbnail",
                "video/original",
                "video/thumbnail",
                "video/carousel"
            ]
        );
        Ok(())
    }
}
