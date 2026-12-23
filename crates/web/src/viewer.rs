use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Html,
};
use fulgorart_storage::original_key;
use minijinja::context;

use crate::{
    index::{cards, GalleryQuery},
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
    let url = resolve_image_url(
        &state,
        &original_key(&asset.s3_key_base),
        &asset.content_type,
        asset.filename.as_deref().unwrap_or("image"),
    )
    .await;
    let artist = crate::artist::get(&state.db, meta.author_id).await?;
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
            .gallery_post(filter, post)
            .await
            .map_err(internal)?;
        if images.len() > 1 {
            siblings = cards(&state, &images, query.blur).await;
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
            id, asset, meta, artist, size, url, tags, siblings, previous, next, suffix => query.suffix()?,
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
            .claim_image_asset_upload_with_filename(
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
            .await?
            .unwrap()
            .asset;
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
