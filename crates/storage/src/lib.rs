mod preview;
pub use preview::{image_preview, Preview};

use anyhow::{Context, Result};
use aws_sdk_s3::primitives::ByteStream;
use base64::Engine;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::instrument;

#[derive(Debug, Clone)]
pub struct R2Config {
    pub bucket: String,
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl R2Config {
    pub fn from_env() -> Self {
        Self {
            bucket: std::env::var("FULGORART_R2_BUCKET")
                .unwrap_or_else(|_| "fulgorart-images".to_string()),
            endpoint: std::env::var("FULGORART_R2_ENDPOINT")
                .unwrap_or_else(|_| "https://example.r2.cloudflarestorage.com".to_string()),
            access_key_id: std::env::var("FULGORART_R2_ACCESS_KEY_ID").unwrap_or_default(),
            secret_access_key: std::env::var("FULGORART_R2_SECRET_ACCESS_KEY").unwrap_or_default(),
        }
    }
}

#[derive(Clone)]
pub struct R2Client {
    client: aws_sdk_s3::Client,
    endpoint_url: String,
    bucket: String,
}

impl R2Client {
    pub async fn new(config: &R2Config) -> Result<Self> {
        use aws_credential_types::Credentials;

        let creds = Credentials::new(
            &config.access_key_id,
            &config.secret_access_key,
            None,
            None,
            "fulgorart",
        );

        let s3_config = aws_sdk_s3::Config::builder()
            .credentials_provider(creds)
            .endpoint_url(&config.endpoint)
            .region(aws_sdk_s3::config::Region::new("auto"))
            .force_path_style(true)
            .build();

        let client = aws_sdk_s3::Client::from_conf(s3_config);
        Ok(R2Client {
            client,
            endpoint_url: config.endpoint.clone(),
            bucket: config.bucket.clone(),
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    #[instrument(skip(self))]
    pub async fn download(&self, key: &str) -> Result<bytes::Bytes> {
        let output = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to get object {key} from bucket {}: {e:?}",
                    self.bucket
                )
            })?;

        let data = output
            .body
            .collect()
            .await
            .with_context(|| format!("Failed to read object body for key {key}"))?
            .into_bytes();

        Ok(data)
    }

    #[instrument(skip(self, data))]
    pub async fn upload(&self, key: &str, data: Vec<u8>, content_type: &str) -> Result<()> {
        self.put(key, ByteStream::from(data), content_type, None)
            .await
    }

    async fn put(
        &self,
        key: &str,
        body: ByteStream,
        content_type: &str,
        sha256: Option<String>,
    ) -> Result<()> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .body(body)
            .set_checksum_sha256(sha256)
            .content_type(content_type)
            .send()
            .await?;
        Ok(())
    }

    /// Upload an in-memory download without copying the original bytes.
    pub async fn upload_bytes_with_thumbnail(
        &self,
        key_base: &str,
        data: bytes::Bytes,
        preview: Preview,
    ) -> Result<()> {
        self.put(
            &original_key(key_base),
            ByteStream::from(data),
            preview.content_type,
            None,
        )
        .await?;
        self.upload(
            &thumbnail_key(key_base),
            preview.thumbnail,
            thumbnail_content_type(preview.content_type),
        )
        .await
    }

    /// Stream the original directly from disk, including on SDK retries.
    pub async fn upload_file_with_thumbnail(
        &self,
        key_base: &str,
        path: &Path,
        preview: Preview,
        digest: [u8; 32],
    ) -> Result<()> {
        let stream = ByteStream::from_path(path).await?;
        // The checksum also detects changes between hashing and upload.
        let checksum = base64::engine::general_purpose::STANDARD.encode(digest);
        self.put(
            &original_key(key_base),
            stream,
            preview.content_type,
            Some(checksum),
        )
        .await?;
        self.upload(
            &thumbnail_key(key_base),
            preview.thumbnail,
            thumbnail_content_type(preview.content_type),
        )
        .await
    }

    pub fn object_url(&self, key: &str) -> String {
        format!(
            "{}/{}/{}",
            self.endpoint_url.trim_end_matches('/'),
            self.bucket,
            key
        )
    }

    #[instrument(skip(self))]
    pub async fn presigned_object_url(
        &self,
        key: &str,
        ttl: Duration,
        content_type: &str,
        filename: &str,
    ) -> Result<String> {
        self.presigned_url(
            key,
            ttl,
            content_type,
            &format!(r#"attachment; filename="{filename}""#),
        )
        .await
    }

    pub async fn presigned_playback_url(
        &self,
        key: &str,
        ttl: Duration,
        content_type: &str,
    ) -> Result<String> {
        self.presigned_url(key, ttl, content_type, "inline").await
    }

    async fn presigned_url(
        &self,
        key: &str,
        ttl: Duration,
        content_type: &str,
        disposition: &str,
    ) -> Result<String> {
        let presigning_config = aws_sdk_s3::presigning::PresigningConfig::expires_in(ttl)?;
        let presigned_request = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .response_cache_control(format!("public, max-age={}", ttl.as_secs()))
            .response_content_type(content_type)
            .response_content_disposition(disposition)
            .presigned(presigning_config)
            .await
            .with_context(|| format!("Failed to presign object URL for key {key}"))?;

        Ok(presigned_request.uri().to_string())
    }

    pub fn canonical_key_base(category: &str, filename: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        format!("{category}/{filename}.{now}")
    }
}

pub fn original_key(key_base: &str) -> String {
    format!("{key_base}/original")
}

pub fn thumbnail_key(key_base: &str) -> String {
    format!("{key_base}/thumbnail")
}

pub fn thumbnail_content_type(original: &str) -> &'static str {
    if original.starts_with("video/") {
        "image/gif"
    } else {
        "image/webp"
    }
}
