use axum::{
    extract::{OriginalUri, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
};
use fulgorart_storage::{self as storage};
use minijinja::context;
use serde::{Deserialize, Serialize};

use fulgorart_db::{DirectoryQuery, GalleryFilter, ImageAssetRow, ImageGroupRow};

use crate::{internal, render_template, resolve_image_url, AppState};

const INDEX_PAGE_SIZE: i64 = 60;
/// Images on the first page fetched immediately with high priority (above the fold).
const EAGER_IMAGE_COUNT: usize = 4;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ImageCardView {
    pub(crate) id: i64,
    url: String,
    carousel: Option<String>,
    /// Thumbnail size in px. Thumbnails keep the original's aspect ratio at
    /// THUMBNAIL_WIDTH wide, so the browser can reserve the card's height
    /// before the image arrives. `None` when the original size is unknown.
    width: Option<i64>,
    height: Option<i64>,
    post_id: Option<i64>,
    /// Images grouped into this card (same post, matching the search); >1 shows
    /// a count badge.
    group_size: i64,
    blurred: bool,
    video: bool,
}

/// Reference width for reserving space before a preview loads.
const THUMBNAIL_WIDTH: i64 = 480;

/// Thumbnail size for an original of `width`x`height`, scaled to
/// THUMBNAIL_WIDTH wide. Only the aspect ratio matters to the page (cards are
/// full column width); it lets the browser size the card before the image loads.
fn thumbnail_size(width: Option<i64>, height: Option<i64>) -> (Option<i64>, Option<i64>) {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let th = ((h as f64) * (THUMBNAIL_WIDTH as f64) / (w as f64))
                .round()
                .max(1.0) as i64;
            (Some(THUMBNAIL_WIDTH), Some(th))
        }
        _ => (None, None),
    }
}

#[derive(Deserialize, Serialize, Default)]
#[serde(default)]
pub(crate) struct GalleryQuery {
    #[serde(skip_serializing)]
    page: Option<i64>,
    #[serde(skip_serializing)]
    per_page: Option<i64>,
    q: String,
    trash: String,
    #[serde(flatten)]
    pub filter: GalleryFilter,
    #[serde(skip)]
    pub blur: bool,
}

impl GalleryQuery {
    pub fn prepare(&mut self, headers: &HeaderMap) {
        (self.filter.include, self.filter.exclude) = parse_tag_query(&self.q);
        self.filter.trash = self.trash == "1";
        self.filter.max_rating = rating_limit(headers);
        self.blur = cookie(headers, "fa-blur") == "1";
    }

    pub fn post_filter(&self) -> GalleryFilter {
        GalleryFilter {
            trash: self.filter.trash,
            max_rating: self.filter.max_rating,
            ..Default::default()
        }
    }

    pub fn suffix(&self) -> Result<String, StatusCode> {
        let encoded = serde_urlencoded::to_string(self).map_err(internal)?;
        let params = encoded
            .split('&')
            .filter(|pair| !pair.ends_with('='))
            .collect::<Vec<_>>();
        Ok(if params.is_empty() {
            String::new()
        } else {
            format!("?{}", params.join("&"))
        })
    }
}

pub(crate) fn cookie<'a>(headers: &'a HeaderMap, key: &str) -> &'a str {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == key)
        .map_or("", |(_, value)| value)
}

pub(crate) fn rating_limit(headers: &HeaderMap) -> Option<i64> {
    match cookie(headers, "fa-limit") {
        "general" => Some(0),
        "sensitive" => Some(1),
        "questionable" => Some(2),
        _ => None,
    }
}

/// Most tags one search may use.
const MAX_SEARCH_TAGS: usize = 12;

/// Booru-style tag search: space-separated tags must all be present;
/// `-tag` excludes images that have it. Duplicates are dropped.
fn parse_tag_query(query: &str) -> (Vec<String>, Vec<String>) {
    let (mut include, mut exclude) = (Vec::<String>::new(), Vec::<String>::new());
    for token in query.split_whitespace().take(MAX_SEARCH_TAGS) {
        let (list, tag) = match token.strip_prefix('-') {
            Some(tag) if !tag.is_empty() => (&mut exclude, tag),
            Some(_) => continue, // a lone "-"
            None => (&mut include, token),
        };
        if !list.iter().any(|t| t == tag) {
            list.push(tag.to_owned());
        }
    }
    (include, exclude)
}

pub(crate) async fn thumbnail_url(state: &AppState, asset: &ImageAssetRow) -> String {
    if matches!(state.storage, storage::MediaStorage::Local(_)) {
        return format!("/media/{}/thumbnail", asset.id);
    }
    resolve_image_url(
        state,
        &storage::thumbnail_key(&asset.s3_key_base),
        storage::thumbnail_content_type(&asset.content_type),
        asset.filename.as_deref().unwrap_or("preview"),
    )
    .await
}

pub(crate) async fn carousel_url(state: &AppState, asset: &ImageAssetRow) -> Option<String> {
    if asset.content_type.starts_with("video/") {
        return None;
    }
    if matches!(state.storage, storage::MediaStorage::Local(_)) {
        return Some(format!("/media/{}/carousel", asset.id));
    }
    Some(
        resolve_image_url(
            state,
            &storage::carousel_key(&asset.s3_key_base),
            "image/webp",
            asset.filename.as_deref().unwrap_or("preview"),
        )
        .await,
    )
}

pub(crate) async fn cards(
    state: &AppState,
    groups: &[ImageGroupRow],
    blur: bool,
    use_carousel: bool,
) -> Vec<ImageCardView> {
    let mut cards = Vec::with_capacity(groups.len());
    for group in groups {
        let img = &group.asset;
        let url = thumbnail_url(state, img).await;
        let (width, height) = thumbnail_size(img.width, img.height);
        cards.push(ImageCardView {
            id: img.id,
            url,
            carousel: if use_carousel {
                carousel_url(state, img).await
            } else {
                None
            },
            width,
            height,
            post_id: img.post_id,
            group_size: group.group_size,
            blurred: blur && group.rating_rank != 0,
            video: img.content_type.starts_with("video/"),
        });
    }
    cards
}

async fn card_html(
    state: &AppState,
    groups: &[ImageGroupRow],
    query: &GalleryQuery,
    eager_count: usize,
    use_carousel: bool,
) -> Result<String, StatusCode> {
    let images = cards(state, groups, query.blur, use_carousel).await;
    render_template(
        "index_cards.html",
        context! {images, eager_count, suffix => query.suffix()?},
    )
    .await
    .map_err(internal)
}

async fn gallery_page(
    state: &AppState,
    query: &GalleryQuery,
    page: i64,
    size: i64,
) -> Result<(Vec<ImageGroupRow>, bool), StatusCode> {
    let offset = (page.max(1) - 1).saturating_mul(size);
    let mut groups = state
        .db
        .gallery_groups(&query.filter, size + 1, offset)
        .await
        .map_err(internal)?;
    let more = groups.len() > size as usize;
    groups.truncate(size as usize);
    Ok((groups, more))
}

pub(crate) async fn get_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(mut query): Query<GalleryQuery>,
) -> Result<Html<String>, StatusCode> {
    query.prepare(&headers);
    let (groups, has_more) = gallery_page(&state, &query, 1, INDEX_PAGE_SIZE).await?;
    let cards_html = card_html(&state, &groups, &query, EAGER_IMAGE_COUNT, false).await?;
    let sources = state.db.gallery_sources().await.map_err(internal)?;
    let artist = crate::artist::get(&state.db, query.filter.author.parse().ok()).await?;
    let (trash_ids, pending) = if query.filter.trash {
        (
            state.db.trash_ids().await.map_err(internal)?,
            state.db.pending_trash_count().await.map_err(internal)?,
        )
    } else {
        (Vec::new(), 0)
    };
    render_template(
        "index.html",
        context! {
            count => groups.len(), cards_html, has_more, trash_ids, pending, per_page => INDEX_PAGE_SIZE,
            q => query.q, f => query.filter, suffix => query.suffix()?, sources, artist,
            limit => cookie(&headers,"fa-limit"), blur => query.blur, trash => query.filter.trash,
        },
    )
    .await
    .map(Html)
    .map_err(internal)
}

pub(crate) async fn get_index_cards(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(mut query): Query<GalleryQuery>,
) -> Result<Response, StatusCode> {
    query.prepare(&headers);
    let size = query.per_page.unwrap_or(INDEX_PAGE_SIZE).clamp(1, 120);
    let (groups, has_more) = gallery_page(&state, &query, query.page.unwrap_or(1), size).await?;
    let mut response = Html(card_html(&state, &groups, &query, 0, false).await?).into_response();
    response.headers_mut().insert(
        header::HeaderName::from_static("x-has-more"),
        HeaderValue::from_static(if has_more { "true" } else { "false" }),
    );
    Ok(response)
}

pub(crate) async fn get_post_cards(
    State(state): State<AppState>,
    Path(post_id): Path<i64>,
    headers: HeaderMap,
    Query(mut query): Query<GalleryQuery>,
) -> Result<Html<String>, StatusCode> {
    query.prepare(&headers);
    let groups = state
        .db
        .gallery_post(&query.post_filter(), post_id)
        .await
        .map_err(internal)?;
    card_html(&state, &groups, &query, 0, true).await.map(Html)
}

pub(crate) async fn directory(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Query(query): Query<DirectoryQuery>,
) -> Result<Html<String>, StatusCode> {
    let artists = uri.path() == "/artists";
    let categories = if artists {
        state.db.gallery_sources().await
    } else {
        state.db.tag_categories().await
    }
    .map_err(internal)?;
    let page = query.page.unwrap_or(1).max(1);
    const SIZE: i64 = 60;
    let mut entries = state
        .db
        .directory(
            artists,
            &query,
            rating_limit(&headers),
            SIZE + 1,
            (page - 1).saturating_mul(SIZE),
        )
        .await
        .map_err(internal)?;
    let more = entries.len() > SIZE as usize;
    entries.truncate(SIZE as usize);
    let profiles = if artists {
        let ids: Vec<_> = entries.iter().map(|row| row.id).collect();
        crate::artist::profiles(&state.db, &ids).await?
    } else {
        Default::default()
    };
    render_template(
        "directory.html",
        context! { artists, profiles, query, categories, entries, page, more },
    )
    .await
    .map(Html)
    .map_err(internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_links_keep_filters_but_drop_pagination_and_private_preferences() {
        let mut query: GalleryQuery = serde_urlencoded::from_str(
            "q=sky+-rain&page=2&per_page=30&tag=a%26b&artist=R%2BD&sort=random&seed=15&trash=1",
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("fa-limit=general; fa-blur=1"),
        );
        query.prepare(&headers);
        assert_eq!(query.filter.max_rating, Some(0));
        assert!(query.blur && query.filter.trash);
        let suffix = query.suffix().unwrap();
        assert!(!suffix.contains("page") && !suffix.contains("blur") && !suffix.contains("limit"));
        let mut back: GalleryQuery = serde_urlencoded::from_str(&suffix[1..]).unwrap();
        back.prepare(&headers);
        assert_eq!(back.filter.include, ["sky"]);
        assert_eq!(back.filter.exclude, ["rain"]);
        assert_eq!(back.filter.artist, "R+D");
        assert_eq!(back.filter.tag, "a&b");
        assert_eq!(back.filter.seed, "15");
        assert_eq!(back.filter.sort, "random");
        assert!(back.filter.trash);
    }

    fn tags(v: &[&str]) -> Vec<String> {
        v.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn parses_include_and_exclude_tags() {
        assert_eq!(
            parse_tag_query("  1girl pink_hair  -explicit "),
            (tags(&["1girl", "pink_hair"]), tags(&["explicit"]))
        );
        assert_eq!(parse_tag_query(""), (vec![], vec![]));
        // a lone "-" is ignored, duplicates dropped, names kept verbatim
        assert_eq!(
            parse_tag_query("- 1girl 1girl -x -x :o"),
            (tags(&["1girl", ":o"]), tags(&["x"]))
        );
    }

    #[test]
    fn caps_number_of_search_tags() {
        let many = (0..30)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(parse_tag_query(&many).0.len(), MAX_SEARCH_TAGS);
    }

    #[test]
    fn thumbnail_size_scales_to_thumbnail_width() {
        assert_eq!(
            thumbnail_size(Some(1200), Some(1800)),
            (Some(480), Some(720))
        );
        assert_eq!(
            thumbnail_size(Some(7016), Some(4961)),
            (Some(480), Some(339))
        );
    }

    #[test]
    fn keeps_aspect_ratio_of_small_originals() {
        assert_eq!(thumbnail_size(Some(308), Some(400)), (Some(480), Some(623)));
    }

    #[test]
    fn unknown_size_gives_none() {
        assert_eq!(thumbnail_size(None, Some(10)), (None, None));
        assert_eq!(thumbnail_size(Some(0), Some(10)), (None, None));
    }
}
