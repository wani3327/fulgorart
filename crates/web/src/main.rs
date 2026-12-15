mod api;
mod index;
mod recognition;

use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, State},
    http::{header, Request, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
    Router,
};
use base64::Engine;
use fulgorart_db::{Db, DbConfig};
use fulgorart_storage::{self as storage, R2Client, R2Config};
use minijinja::{context, AutoEscape, Environment, Error, ErrorKind};
use serde::Serialize;
use tokio::sync::RwLock;

const IMAGE_URL_TTL_SECS: u64 = 60 * 60;
const IMAGE_URL_CACHE_REFRESH_SECS: u64 = 5;

#[derive(Debug, Clone)]
struct WebConfig {
    password: Option<String>,
    port: u16,
}

impl WebConfig {
    fn from_env() -> Self {
        Self {
            password: std::env::var("FULGORART_PASSWORD").ok(),
            port: std::env::var("FULGORART_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(3000),
        }
    }
}

#[derive(Clone)]
struct AppState {
    db: Db,
    storage: R2Client,
    config: WebConfig,
    presigned_urls: Arc<RwLock<HashMap<String, CachedPresignedUrl>>>,
}

pub struct CachedPresignedUrl {
    url: String,
    expires_at: Instant,
}

/// s3 key to working image url
async fn resolve_image_url(
    state: &AppState,
    s3_key: &str,
    content_type: &str,
    filename: &str,
) -> String {
    // checking cache. The read guard must be dropped before taking the write
    // lock below, otherwise this task waits on itself forever. Keep the lookup
    // in its own statement so the guard ends at the semicolon.
    let cached = state
        .presigned_urls
        .read()
        .await
        .get(s3_key)
        .map(|c| (c.url.clone(), c.expires_at));

    if let Some((url, expires_at)) = cached {
        if Instant::now() <= expires_at {
            return url;
        }

        // drop outdated; another task may have refreshed it meanwhile
        let mut map = state.presigned_urls.write().await;
        if let Some(c) = map.get(s3_key) {
            if Instant::now() > c.expires_at {
                map.remove(s3_key);
            } else {
                return c.url.clone();
            }
        }
    }

    let ttl = Duration::from_secs(IMAGE_URL_TTL_SECS);
    match state
        .storage
        .presigned_object_url(s3_key, ttl, content_type, filename)
        .await
    {
        Ok(url) => {
            let expires_at = Instant::now()
                + ttl.saturating_sub(Duration::from_secs(IMAGE_URL_CACHE_REFRESH_SECS));
            state.presigned_urls.write().await.insert(
                s3_key.to_owned(),
                CachedPresignedUrl {
                    url: url.clone(),
                    expires_at,
                },
            );
            url
        }
        Err(error) => {
            tracing::warn!(%s3_key, ?error, "Failed to create presigned URL, falling back to object URL");
            state.storage.object_url(s3_key)
        }
    }
}

async fn check_auth(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    if let Some(expected) = &state.config.password {
        let credentials = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.strip_prefix("Basic "))
            .and_then(|encoded| {
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()
            })
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let password = credentials
            .as_deref()
            .and_then(|value| value.split_once(':'))
            .map(|(_, pass)| pass);
        if password != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    r#"Basic realm="FulgorArt", charset="UTF-8""#,
                )],
            )
                .into_response();
        }
    }
    next.run(req).await
}

#[derive(Clone, Debug, Serialize)]
struct TagView {
    id: i64,
    character: bool,
    name: String,
}

async fn render_template(name: &str, context: impl Serialize) -> Result<String, minijinja::Error> {
    let path = format!("{}/templates/{}", env!("CARGO_MANIFEST_DIR"), name);
    let source = tokio::fs::read_to_string(FsPath::new(&path))
        .await
        .map_err(|error| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("failed to read {path:?}"),
            )
            .with_source(error)
        })?;

    let mut environment = Environment::new();
    environment.set_auto_escape_callback(|name| {
        if name.ends_with(".html") {
            AutoEscape::Html
        } else {
            AutoEscape::None
        }
    });
    let controls;
    if matches!(name, "image.html" | "review.html") {
        controls = tokio::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/templates/review_controls.html"
        ))
        .await
        .map_err(|e| {
            Error::new(ErrorKind::InvalidOperation, "Missing review controls").with_source(e)
        })?;
        environment.add_template("review_controls.html", &controls)?;
    }
    environment.add_template(name, &source)?;
    environment.get_template(name)?.render(context)
}

async fn review_script() -> Result<impl IntoResponse, StatusCode> {
    let script =
        tokio::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/review.js"))
            .await
            .map_err(recognition::internal)?;
    Ok((
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        script,
    ))
}

async fn get_stylesheet() -> Result<impl IntoResponse, StatusCode> {
    let stylesheet =
        tokio::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/style.css"))
            .await
            .map_err(|error| {
                tracing::error!(?error, "Failed to read stylesheet");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;

    Ok((
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        stylesheet,
    ))
}

async fn get_image_page(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Html<String>, StatusCode> {
    let asset = state
        .db
        .get_image_asset_by_id(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let s3_key = storage::original_key(&asset.s3_key_base);
    let def_filename = "image".to_string();
    let filename = asset.filename.as_ref().unwrap_or(&def_filename);
    let url = resolve_image_url(&state, &s3_key, &asset.content_type, filename).await;

    // other images of the same post, shown as a strip (current one highlighted)
    let mut siblings = Vec::new();
    if let Some(post_id) = asset.post_id {
        let images = state
            .db
            .list_post_images(post_id, &[], &[])
            .await
            .unwrap_or_default();
        if images.len() > 1 {
            for img in &images {
                siblings.push(index::card_view(&state, img, 1).await);
            }
        }
    }

    let tags = state.db.get_image_tags(id).await.unwrap_or_default();
    let suggestions = state
        .db
        .suggestions(id)
        .await
        .map_err(recognition::internal)?;
    let reference = state
        .db
        .reference(id)
        .await
        .map_err(recognition::internal)?;
    let rendered_tags = tags
        .into_iter()
        .map(|tag| TagView {
            id: tag.id,
            character: tag.category.as_deref() == Some("character"),
            name: tag.name,
        })
        .collect::<Vec<_>>();

    Ok(Html(
        render_template(
            "image.html",
            context! {
                id,
                url,
                tags => rendered_tags,
                siblings,
                suggestions,
                reference,
            },
        )
        .await
        .map_err(|error| {
            tracing::error!(?error, "Failed to render image template");
            StatusCode::INTERNAL_SERVER_ERROR
        })?,
    ))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let db_config = DbConfig::from_env();
    let config = WebConfig::from_env();
    let db = Db::connect(&db_config.path).await?;
    let storage = R2Client::new(&R2Config::from_env()).await?;

    let state = AppState {
        db,
        storage,
        config: config.clone(),
        presigned_urls: Arc::new(RwLock::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/style.css", get(get_stylesheet))
        .route("/", get(index::get_index))
        .route("/api/index/cards", get(index::get_index_cards))
        .route("/api/posts/:post_id/cards", get(index::get_post_cards))
        .route("/image/:id", get(get_image_page))
        .route("/review.js", get(review_script))
        .route("/review", get(recognition::review))
        .route(
            "/api/images/:id/reference",
            post(recognition::set_reference).delete(recognition::remove_reference),
        )
        .route(
            "/api/images/:id/suggestions/:tag",
            post(recognition::decide),
        )
        .route("/api/worker/images", get(recognition::manifest))
        .route(
            "/api/worker/images/:id/original",
            get(recognition::original),
        )
        .route("/api/worker/images/:id/results", post(recognition::results))
        .route("/api/images", get(api::list_images))
        .route("/api/images/:id", get(api::get_image))
        .route("/api/images/:id/tags", post(api::add_tag))
        .route("/api/images/:id/tags/:tag_id", delete(api::delete_tag))
        .route("/api/tags", get(api::list_tags))
        .route("/api/tags/suggest", get(api::suggest_tags))
        .layer(middleware::from_fn_with_state(state.clone(), check_auth))
        .with_state(state);

    let addr = format!("0.0.0.0:{}", config.port);
    tracing::info!("Listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_state() -> AppState {
        let db_path = FsPath::new(":memory:");
        let storage = R2Client::new(&R2Config {
            bucket: "bucket".into(),
            endpoint: "https://example.invalid".into(),
            access_key_id: "id".into(),
            secret_access_key: "secret".into(),
        })
        .await
        .unwrap();
        AppState {
            db: Db::connect(db_path).await.unwrap(),
            storage,
            config: WebConfig {
                password: None,
                port: 0,
            },
            presigned_urls: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    // Regression: an expired cache entry used to deadlock (read guard held while taking the write lock).
    #[tokio::test]
    async fn expired_cache_entry_is_refreshed_without_deadlock() {
        let state = test_state().await;
        state.presigned_urls.write().await.insert(
            "key".into(),
            CachedPresignedUrl {
                url: "stale".into(),
                expires_at: Instant::now() - Duration::from_secs(1),
            },
        );

        let url = tokio::time::timeout(
            Duration::from_secs(5),
            resolve_image_url(&state, "key", "image/webp", "image"),
        )
        .await
        .expect("resolve_image_url deadlocked on an expired cache entry");

        assert_ne!(url, "stale");
        let cached = state.presigned_urls.read().await;
        assert_eq!(
            cached.get("key").map(|c| c.url.as_str()),
            Some(url.as_str())
        );
    }

    #[tokio::test]
    async fn worker_manifest_requires_an_enabled_password() {
        let state = test_state().await;
        let response = recognition::manifest(
            State(state),
            axum::extract::Query(recognition::Page::default()),
        )
        .await;
        assert!(matches!(response, Err(StatusCode::FORBIDDEN)));
    }

    #[tokio::test]
    async fn review_groups_matching_sources_and_escapes_names() {
        let suggestions = ["pixiv", "ccip"].map(|source| {
            context! {
                tag_id => 8, name => "<mika>", source, score => Some(0.95),
            }
        });
        let items = [context! { card => context!{ id => 42, url => "/image" }, suggestions }];
        let html = render_template("review.html", context! {items, references => false})
            .await
            .unwrap();
        assert!(html.contains("&lt;mika&gt;"));
        assert!(html.contains("ccip") && html.contains("pixiv"));
        assert_eq!(html.matches("data-choice=\"accept\"").count(), 1);
    }
}
