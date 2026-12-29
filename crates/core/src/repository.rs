//! Worker protocol v1. Local repositories leave signed transfers empty.
//! Tokens and signed requests are credentials, deliberately without Debug.
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub const LEASE_SECONDS: i64 = 600;
pub const RENEW_SECONDS: u64 = 120;
pub const MAX_BATCH: u32 = 100;
#[derive(Debug, thiserror::Error, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WorkerError {
    #[error("invalid request")]
    Invalid,
    #[error("worker authorization failed")]
    Unauthorized,
    #[error("claim expired")]
    Expired,
    #[error("claim ownership conflict")]
    Conflict,
    #[error("worker service error")]
    Internal,
}
/// The post an image belongs to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportPost {
    /// `post.source_type`, also the R2 key prefix (e.g. "pixiv", "x").
    pub source_type: String,
    pub source_post_id: String,
    pub source_post_url: String,
    pub posted_at: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub raw_json: Option<String>,
    pub author: Option<ImportAuthor>,
    /// Position within the source post, used for ordering and completion checks.
    pub position: Option<MediaPosition>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaPosition {
    pub index: u32,
    pub count: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportAuthor {
    pub source_author_id: String,
    pub name: Option<String>,
    pub url: Option<String>,
    pub profile_url: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SourceLookup {
    pub source_type: String,
    pub source_post_id: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ImportCheck {
    pub sha256: String,
    pub post: ImportPost,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct UploadRequest {
    pub check: ImportCheck,
    pub filename: String,
    pub width: u32,
    pub height: u32,
    pub file_size: i64,
    pub content_type: String,
    pub source_url: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Lease {
    pub id: i64,
    pub token: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct SignedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct UploadUrls {
    pub original: SignedRequest,
    pub preview: SignedRequest,
    pub carousel: Option<SignedRequest>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Upload {
    pub lease: Lease,
    pub key: String,
    pub urls: Option<UploadUrls>,
}
#[derive(Clone, Serialize, Deserialize)]
pub enum UploadClaim {
    Duplicate { promoted: bool },
    Busy,
    Owned(Upload),
}
#[derive(Clone, Serialize, Deserialize)]
pub struct TagJob {
    pub lease: Lease,
    pub image_id: i64,
    pub key: String,
    pub download: Option<SignedRequest>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Prediction {
    pub name: String,
    pub category: String,
    pub score: f64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct TagResult {
    pub lease: Lease,
    pub predictions: Vec<Prediction>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct TagFailure {
    pub lease: Lease,
    pub message: String,
}

#[async_trait]
pub trait ImportRepository: Send + Sync {
    async fn lookup_source_post(&self, request: SourceLookup) -> Result<bool>;
    /// Some(promoted) for completed duplicates.
    async fn check_completed_import(&self, request: ImportCheck) -> Result<Option<bool>>;
    async fn claim_upload(&self, request: UploadRequest) -> Result<UploadClaim>;
    async fn complete_upload(&self, lease: Lease) -> Result<()>;
    async fn release_upload(&self, lease: Lease) -> Result<()>;
    async fn renew_upload(&self, lease: Lease) -> Result<()>;
}
#[async_trait]
pub trait TagRepository: Send + Sync {
    async fn claim_tag_jobs(&self, limit: u32) -> Result<Vec<TagJob>>;
    async fn complete_tag_job(&self, result: TagResult) -> Result<()>;
    async fn fail_tag_job(&self, failure: TagFailure) -> Result<()>;
    /// Return refreshed download grants for jobs still owned.
    async fn renew_tag_jobs(&self, leases: Vec<Lease>) -> Result<Vec<TagJob>>;
}
