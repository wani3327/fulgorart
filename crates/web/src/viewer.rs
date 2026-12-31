use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Html,
};
use fulgorart_storage::original_key;
use minijinja::context;

use crate::{
    index::{cards, carousel_url, thumbnail_url, GalleryQuery},
    internal, render_template, resolve_image_url, AppState,
};

pub async fn image(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Query(mut query): Query<GalleryQuery>,
) -> Result<Html<String>, StatusCode> {
    query.prepare(&headers);
    let filter = &query.filter;
    let (asset, mut meta) = state
        .db
        .image_metadata(id, filter.trash)
        .await
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)?;
    if filter
        .max_rating
        .is_some_and(|max| !(0..=max).contains(&meta.rating_rank))
    {
        return render_template("image.html", context! {hidden => true})
            .await
            .map(Html)
            .map_err(internal);
    }
    // Post URLs come from imported metadata, including gallery-dl sidecars.
    meta.source_post_url = meta
        .source_post_url
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"));
    let original = original_key(&asset.s3_key_base);
    let url = if matches!(state.storage, fulgorart_storage::MediaStorage::Local(_)) {
        format!("/media/{id}/original")
    } else {
        resolve_image_url(
            &state,
            &original,
            &asset.content_type,
            asset.filename.as_deref().unwrap_or("image"),
        )
        .await
    };
    // The download URL has attachment disposition. Sign an inline URL for
    // playback separately so it cannot replace the cached download link.
    let poster = thumbnail_url(&state, &asset).await;
    let playback = if asset.content_type.starts_with("video/") {
        let ttl = std::time::Duration::from_secs(crate::IMAGE_URL_TTL_SECS);
        let stream = if let Ok(r2) = state.storage.r2() {
            r2.presigned_playback_url(&original, ttl, &asset.content_type)
                .await
                .map_err(internal)?
        } else {
            url.clone()
        };
        Some(stream)
    } else {
        None
    };
    let carousel = carousel_url(&state, &asset).await;
    let artist = crate::artist::get(&state.db, meta.author_id).await?;
    let suggestions = state.db.suggestions(id).await.map_err(internal)?;
    let reference = state.db.reference(id).await.map_err(internal)?;
    let model_predictions = state
        .db
        .image_model_predictions(id)
        .await
        .map_err(internal)?;
    let tags = state.db.image_tag_details(id).await.map_err(internal)?;
    let (previous, next) = state
        .db
        .gallery_neighbors(filter, id)
        .await
        .map_err(internal)?
        .unwrap_or_default();
    let mut siblings = Vec::new();
    if let Some(post) = asset.post_id {
        let images = state
            .db
            .gallery_post(&query.post_filter(), post)
            .await
            .map_err(internal)?;
        if images.len() > 1 {
            siblings = cards(&state, &images, query.blur, true).await;
        }
    }
    let size = asset.file_size.map(|bytes| {
        if bytes >= 1048576 {
            format!("{:.2} MiB", bytes as f64 / 1048576.)
        } else if bytes >= 1024 {
            format!("{:.1} KiB", bytes as f64 / 1024.)
        } else {
            format!("{bytes} B")
        }
    });
    render_template(
        "image.html",
        context! {
            id, asset, meta, artist, size, url, carousel, playback, poster, tags, model_predictions, suggestions, reference, siblings, previous, next,
            suffix => query.suffix()?,
            blurred => query.blur && meta.rating_rank != 0, trash => filter.trash,
        },
    )
    .await
    .map(Html)
    .map_err(internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fulgorart_db::GalleryImportPostArgs;

    #[tokio::test]
    async fn video_uses_gif_cards_inline_playback_and_manual_tags() -> anyhow::Result<()> {
        let state = crate::tests::test_state().await;
        let asset = state
            .db
            .insert_image_asset(
                None,
                "movie",
                "local/clip",
                Some(640),
                Some(360),
                Some(34000),
                "video/mp4",
                None,
            )
            .await?;
        let request = serde_json::from_value(serde_json::json!({"tag": "action"}))?;
        let status = crate::api::add_tag(State(state.clone()), Path(asset.id), axum::Json(request))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let tag = state.db.image_tag_details(asset.id).await?.pop().unwrap();
        assert_eq!(tag.source, "manual");
        let gallery = crate::index::get_index(
            State(state.clone()),
            HeaderMap::new(),
            Query(GalleryQuery::default()),
        )
        .await
        .unwrap()
        .0;
        assert!(gallery.contains("image%2Fgif"));
        assert!(gallery.contains("video-badge"));
        let render = |headers| {
            image(
                State(state.clone()),
                Path(asset.id),
                headers,
                Query(GalleryQuery::default()),
            )
        };
        let html = render(HeaderMap::new()).await.unwrap().0;
        assert!(html.contains("<video") && html.contains("controls playsinline"));
        assert!(html.contains("response-content-disposition=inline"));
        assert!(html.contains("response-content-disposition=attachment"));
        assert!(html.contains("image%2Fgif"));
        assert!(html.contains("Manual only"));
        assert!(html.contains("id=\"add-tag\"") && html.contains("Remove action"));
        assert!(!html.contains("zoom-image"));
        let status = crate::api::delete_tag(State(state.clone()), Path((asset.id, tag.id)))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(state.db.image_tag_details(asset.id).await?.is_empty());
        let mut headers = HeaderMap::new();
        headers.insert(http::header::COOKIE, "fa-blur=1".parse()?);
        let blurred = render(headers.clone()).await.unwrap().0;
        assert!(blurred.contains("Reveal video") && blurred.contains("hidden controls"));
        headers.insert(http::header::COOKIE, "fa-limit=general".parse()?);
        let hidden = render(headers).await.unwrap().0;
        assert!(!hidden.contains("<video") && !hidden.contains("X-Amz"));
        Ok(())
    }

    #[tokio::test]
    async fn detail_escapes_metadata_and_preserves_tag_confidence() -> anyhow::Result<()> {
        let state = crate::tests::test_state().await;
        let post = GalleryImportPostArgs {
            source_type: "pixiv",
            source_post_id: "42",
            source_post_url: "javascript:alert(1)",
            title: Some("<untrusted>"),
            caption: None,
            uploaded_at: None,
            raw_json: None,
        };
        let post = state.db.insert_post(&post, None).await?;
        let asset = state
            .db
            .insert_image_asset_with_filename(
                Some(post.id),
                "hash",
                "key",
                None,
                Some(1600),
                Some(900),
                Some(1024),
                "image/png",
                None,
            )
            .await?;
        let tag = state.db.get_or_create_tag("sky", Some("general")).await?;
        state
            .db
            .insert_image_tag(asset.id, tag.id, "wd14", Some(0.812))
            .await?;
        let render = |headers| {
            image(
                State(state.clone()),
                Path(asset.id),
                headers,
                Query(GalleryQuery::default()),
            )
        };
        let page = render(HeaderMap::new()).await.unwrap().0;
        let preview = page
            .split("id=\"original\"")
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert!(preview
            .split("data-fallback")
            .next()
            .unwrap()
            .contains("carousel?"));
        assert!(preview
            .split("data-original")
            .nth(1)
            .unwrap()
            .contains("original?"));
        let slides = crate::index::get_post_cards(
            State(state.clone()),
            Path(post.id),
            HeaderMap::new(),
            Query(GalleryQuery::default()),
        )
        .await
        .unwrap()
        .0;
        assert!(slides.contains("carousel?") && !slides.contains("original?"));
        assert!(page.contains("1600 × 900"));
        assert!(page.contains("&lt;untrusted&gt;"));
        assert!(!page.contains("javascript:"));
        assert!(page.contains("WD14 81.2%"));
        let mut headers = HeaderMap::new();
        headers.insert(http::header::COOKIE, "fa-limit=general".parse()?);
        let hidden = render(headers).await.unwrap().0;
        assert!(!hidden.contains("<img"));
        assert!(!hidden.contains("X-Amz"));
        Ok(())
    }
}
