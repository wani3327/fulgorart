mod api;
mod artist;
mod index;
mod recognition;
mod viewer;
mod worker;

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
use fulgorart_db::Db;
use fulgorart_storage::{MediaStorage, R2Config};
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
    fn from_config() -> Self {
        Self {
            password: std::env::var("FULGORART_WEB_PASSWORD")
                .or_else(|_| std::env::var("FULGORART_PASSWORD"))
                .ok(),
            port: fulgorart_core::config::get()
                .web
                .port
                .map_or(3000, |n| n.get()),
        }
    }
}

#[derive(Clone)]
struct AppState {
    db: Db,
    storage: MediaStorage,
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
    let MediaStorage::R2(r2) = &state.storage else {
        return String::new();
    };
    match r2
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
            r2.object_url(s3_key)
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

fn internal(error: impl std::fmt::Debug) -> StatusCode {
    tracing::error!(?error, "Library request failed");
    StatusCode::INTERNAL_SERVER_ERROR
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

async fn get_dashboard(State(state): State<AppState>) -> Result<Html<String>, StatusCode> {
    let sources = state.db.dashboard_sources().await.map_err(|error| {
        tracing::error!(?error, "Failed to load dashboard");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    render_template("dashboard.html", context! { sources })
        .await
        .map(Html)
        .map_err(|error| {
            tracing::error!(?error, "Failed to render dashboard");
            StatusCode::INTERNAL_SERVER_ERROR
        })
}

async fn get_script(Path(name): Path<String>) -> Result<impl IntoResponse, StatusCode> {
    if !matches!(name.as_str(), "gallery.js" | "viewer.js" | "review.js") {
        return Err(StatusCode::NOT_FOUND);
    }
    let path = FsPath::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join(name);
    let script = tokio::fs::read_to_string(path).await.map_err(internal)?;
    Ok((
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        script,
    ))
}

fn main() -> anyhow::Result<()> {
    fulgorart_core::config::load()?;
    run_app().inspect_err(|error| tracing::error!(target: "progress", "{error:#}"))
}

#[tokio::main]
async fn run_app() -> anyhow::Result<()> {
    fulgorart_core::logging::init("web")?;
    let config = WebConfig::from_config();
    let db = Db::connect(&fulgorart_core::config::get().database_path()).await?;
    let settings = &fulgorart_core::config::get().storage;
    let storage = MediaStorage::open(settings, R2Config::from_config(settings)).await?;
    db.bind_storage(&storage.location()).await?;
    let workers = match &storage {
        MediaStorage::Local(_) => Router::new(),
        MediaStorage::R2(_) => worker::routes()?,
    };

    let state = AppState {
        db,
        storage,
        config: config.clone(),
        presigned_urls: Arc::new(RwLock::new(HashMap::new())),
    };
    let app = router(state, workers);
    let addr = format!("0.0.0.0:{}", config.port);
    tracing::info!("Listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

async fn local_media(
    State(state): State<AppState>,
    Path((id, kind)): Path<(i64, String)>,
    req: Request<axum::body::Body>,
) -> Result<Response, StatusCode> {
    let mut asset = state.db.image_metadata(id, false).await.map_err(internal)?;
    if asset.is_none() {
        asset = state.db.image_metadata(id, true).await.map_err(internal)?;
    }
    let (asset, _) = asset.ok_or(StatusCode::NOT_FOUND)?;
    let (key, mime) = match kind.as_str() {
        "original" => (
            fulgorart_storage::original_key(&asset.s3_key_base),
            asset.content_type.as_str(),
        ),
        "thumbnail" => (
            fulgorart_storage::thumbnail_key(&asset.s3_key_base),
            fulgorart_storage::thumbnail_content_type(&asset.content_type),
        ),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let path = state
        .storage
        .local_path(&key)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let mut response = tower_http::services::ServeFile::new(path)
        .try_call(req)
        .await
        .map_err(internal)?
        .into_response();
    if response.status().is_success() {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, mime.parse().map_err(internal)?);
        response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            header::HeaderValue::from_static("nosniff"),
        );
    }
    Ok(response)
}

fn router(state: AppState, workers: Router<AppState>) -> Router {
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
        .route("/api/worker/images", get(recognition::manifest))
        .route(
            "/api/worker/images/:id/original",
            get(recognition::original),
        )
        .route("/api/worker/images/:id/results", post(recognition::results))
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
        .merge(workers)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) async fn test_state() -> AppState {
        let db_path = FsPath::new(":memory:");
        let storage = fulgorart_storage::R2Client::new(&R2Config {
            bucket: "bucket".into(),
            endpoint: "https://example.invalid".into(),
            access_key_id: "id".into(),
            secret_access_key: "secret".into(),
        })
        .await
        .unwrap();
        AppState {
            db: Db::connect(db_path).await.unwrap(),
            storage: MediaStorage::R2(storage),
            config: WebConfig {
                password: None,
                port: 0,
            },
            presigned_urls: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[tokio::test]
    async fn dashboard_renders_empty_and_populated_collections() {
        let mut sources = Vec::new();
        let empty = render_template("dashboard.html", context! { sources => &sources })
            .await
            .unwrap();
        assert!(empty.contains("No images yet"));
        assert!(!empty.contains("% tagged"));

        for source in ["pixiv", "<unsafe>"] {
            sources.push(fulgorart_db::SourceStats {
                source: Some(source.into()),
                last_ingest: Some("2026-01-02 03:04:05".into()),
                images: 4,
                posts: 2,
                uploading: 1,
                queued: 1,
                running: 1,
                tagged: 1,
                failed: 1,
                untracked: 0,
            });
        }
        let page = render_template("dashboard.html", context! { sources })
            .await
            .unwrap();
        assert!(page.contains("Total images</dt><dd>8</dd>"));
        assert!(page.contains("Queued</dt><dd>2</dd>"));
        assert!(page.contains("25.0% tagged"));
        assert!(page.contains("Pixiv"));
        assert!(page.contains("2026-01-02 03:04:05"));
        assert!(page.contains("&lt;unsafe&gt;"));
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
