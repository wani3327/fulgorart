//! The worker API has its own authentication and never proxies media.
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use fulgorart_core::repository::*;
use serde::de::DeserializeOwned;
use subtle::ConstantTimeEq;

use crate::AppState;

struct Auth {
    token: String,
    proxy: Option<IpAddr>,
}

pub fn routes() -> anyhow::Result<Router<AppState>> {
    let token = std::env::var("FULGORART_WORKER_TOKEN").unwrap_or_default();
    if token.trim().is_empty() {
        return Ok(Router::new());
    }
    anyhow::ensure!(
        token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid worker token"
    );
    let proxy = std::env::var("FULGORART_TRUSTED_PROXY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| s.parse())
        .transpose()?;
    Ok(worker_routes(Auth { token, proxy }))
}

fn worker_routes(auth: Auth) -> Router<AppState> {
    let api = Router::new()
        .route("/sources/lookup", post(lookup))
        .route("/imports/check", post(check))
        .route("/imports/claim", post(claim))
        .route("/imports/complete", post(complete))
        .route("/imports/release", post(release))
        .route("/imports/renew", post(renew))
        .route("/tags/claim", post(tag_claim))
        // With low thresholds a WD14 result can include the entire vocabulary.
        .route(
            "/tags/complete",
            post(tag_complete).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route("/tags/fail", post(tag_fail))
        .route("/tags/renew", post(tag_renew))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(Arc::new(auth), authorize));
    Router::new().nest("/api/v1/worker", api)
}

// Trust TLS termination only from the configured immediate peer. The proxy
// must overwrite X-Forwarded-Proto and be the only way to reach that listener.
fn secure_peer(peer: IpAddr, proxy: Option<IpAddr>, headers: &HeaderMap) -> bool {
    match proxy {
        None => peer.is_loopback() && !headers.contains_key("x-forwarded-proto"),
        Some(trusted) => {
            peer == trusted
                && headers
                    .get_all("x-forwarded-proto")
                    .iter()
                    .map(|v| v.as_bytes())
                    .eq([b"https".as_slice()])
        }
    }
}

async fn authorize(
    State(auth): State<Arc<Auth>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let valid = values
        .next()
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|token| bool::from(auth.token.as_bytes().ct_eq(token)));
    if !secure_peer(peer.ip(), auth.proxy, headers) || !valid || values.next().is_some() {
        return Err(ApiError(WorkerError::Unauthorized));
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(response)
}

struct ApiError(WorkerError);
type Reply<T> = Result<Json<T>, ApiError>;

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        // SDK errors can contain signed requests. Do not echo or log them.
        Self(
            error
                .downcast::<WorkerError>()
                .unwrap_or(WorkerError::Internal),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            WorkerError::Invalid => StatusCode::BAD_REQUEST,
            WorkerError::Unauthorized => StatusCode::UNAUTHORIZED,
            WorkerError::Expired => StatusCode::GONE,
            WorkerError::Conflict => StatusCode::CONFLICT,
            WorkerError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(self.0)).into_response()
    }
}

struct Payload<T>(T);

#[axum::async_trait]
impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Payload<T> {
    type Rejection = ApiError;
    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(data)| Self(data))
            .map_err(|_| ApiError(WorkerError::Invalid))
    }
}

fn require(condition: bool) -> Result<(), ApiError> {
    condition
        .then_some(())
        .ok_or(ApiError(WorkerError::Invalid))
}

fn validate_lease(lease: &Lease) -> Result<(), ApiError> {
    require(
        lease.id > 0
            && lease.token.len() == 64
            && lease
                .token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )
}

fn validate_source(source: &str, id: &str) -> Result<(), ApiError> {
    require(
        !source.trim().is_empty()
            && !id.trim().is_empty()
            && source.len() <= 256
            && id.len() <= 1024
            && !matches!(source.trim(), "." | "..")
            && !source.contains(['/', '\\'])
            && !source.chars().any(char::is_control),
    )
}

async fn lookup(State(state): State<AppState>, Payload(r): Payload<SourceLookup>) -> Reply<bool> {
    validate_source(&r.source_type, &r.source_post_id)?;
    Ok(Json(state.db.lookup_source_post(r).await?))
}

async fn check(
    State(state): State<AppState>,
    Payload(r): Payload<ImportCheck>,
) -> Reply<Option<bool>> {
    validate_source(&r.post.source_type, &r.post.source_post_id)?;
    Ok(Json(state.db.check_completed_import(r).await?))
}

async fn claim(
    State(state): State<AppState>,
    Payload(r): Payload<UploadRequest>,
) -> Reply<UploadClaim> {
    validate_source(&r.check.post.source_type, &r.check.post.source_post_id)?;
    require(!r.filename.is_empty() && r.filename.len() <= 1024)?;
    require(matches!(
        r.content_type.as_str(),
        "image/jpeg"
            | "image/png"
            | "image/gif"
            | "image/webp"
            | "video/quicktime"
            | "video/mp4"
            | "video/webm"
            | "video/x-matroska"
            | "video/x-msvideo"
            | "video/ogg"
            | "video/mpeg"
            | "video/x-ms-wmv"
            | "video/x-flv"
    ))?;
    let sha = r.check.sha256.clone();
    let mime = r.content_type.clone();
    let mut result = state.db.claim_upload(r).await?;
    if let UploadClaim::Owned(ref mut upload) = result {
        match state
            .storage
            .r2()?
            .sign_upload(&upload.key, &mime, &sha)
            .await
        {
            Ok(urls) => upload.urls = Some(urls),
            Err(error) => {
                state.db.release_upload(upload.lease.clone()).await?;
                return Err(error.into());
            }
        }
    }
    Ok(Json(result))
}

async fn complete(State(state): State<AppState>, Payload(lease): Payload<Lease>) -> Reply<()> {
    validate_lease(&lease)?;
    if let Some((key, sha, size)) = state.db.upload_for_verification(&lease).await? {
        state.storage.r2()?.verify_upload(&key, &sha, size).await?;
        // Ownership is checked again in the transaction after the HEADs.
        state.db.complete_upload(lease).await?;
    }
    Ok(Json(()))
}

async fn release(State(state): State<AppState>, Payload(lease): Payload<Lease>) -> Reply<()> {
    validate_lease(&lease)?;
    state.db.release_upload(lease).await?;
    Ok(Json(()))
}

async fn renew(State(state): State<AppState>, Payload(lease): Payload<Lease>) -> Reply<()> {
    validate_lease(&lease)?;
    state.db.renew_upload(lease).await?;
    Ok(Json(()))
}

async fn grants(state: &AppState, mut jobs: Vec<TagJob>) -> Reply<Vec<TagJob>> {
    for job in &mut jobs {
        job.download = Some(state.storage.r2()?.sign_download(&job.key).await?);
    }
    Ok(Json(jobs))
}

async fn tag_claim(
    State(state): State<AppState>,
    Payload(limit): Payload<u32>,
) -> Reply<Vec<TagJob>> {
    grants(&state, state.db.claim_tag_jobs(limit).await?).await
}

async fn tag_complete(State(state): State<AppState>, Payload(r): Payload<TagResult>) -> Reply<()> {
    validate_lease(&r.lease)?;
    require(
        r.predictions.len() <= 16384
            && r.predictions.iter().all(|p| {
                !p.name.trim().is_empty()
                    && p.name.len() <= 512
                    && matches!(
                        p.category.as_str(),
                        "general" | "character" | "artist" | "rating" | "meta" | "copyright"
                    )
                    && (0.0..=1.0).contains(&p.score)
            })
            && r.predictions
                .iter()
                .filter(|p| p.category == "rating")
                .count()
                <= 1,
    )?;
    state.db.complete_tag_job(r).await?;
    Ok(Json(()))
}

async fn tag_fail(State(state): State<AppState>, Payload(r): Payload<TagFailure>) -> Reply<()> {
    validate_lease(&r.lease)?;
    require(r.message.len() <= 4096)?;
    state.db.fail_tag_job(r).await?;
    Ok(Json(()))
}

async fn tag_renew(
    State(state): State<AppState>,
    Payload(leases): Payload<Vec<Lease>>,
) -> Reply<Vec<TagJob>> {
    require(leases.len() <= MAX_BATCH as usize)?;
    for lease in &leases {
        validate_lease(lease)?;
    }
    grants(&state, state.db.renew_tag_jobs(leases).await?).await
}

#[cfg(test)]
mod tests;
