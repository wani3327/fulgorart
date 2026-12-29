//! Direct R2 transfers. The worker only receives grants for the two keys
//! allocated by its claim. Never include signed requests in errors or logs.

use super::{carousel_key, original_key, thumbnail_content_type, thumbnail_key, R2Client};
use anyhow::{anyhow, bail, ensure, Result};
use aws_sdk_s3::presigning::{PresignedRequest, PresigningConfig};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use fulgorart_core::repository::{SignedRequest, UploadUrls, LEASE_SECONDS};
use reqwest::{Client, StatusCode, Url};
use std::time::Duration;

fn checksum(hex: &str) -> Result<String> {
    let mut digest = [0u8; 32];
    hex::decode_to_slice(hex, &mut digest)?;
    Ok(STANDARD.encode(digest))
}

fn grant(request: PresignedRequest) -> SignedRequest {
    SignedRequest {
        url: request.uri().to_owned(),
        headers: request
            .headers()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    }
}

fn signing_config() -> Result<PresigningConfig> {
    Ok(PresigningConfig::expires_in(Duration::from_secs(
        LEASE_SECONDS as u64,
    ))?)
}

impl R2Client {
    pub async fn sign_download(&self, key_base: &str) -> Result<SignedRequest> {
        let request = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(original_key(key_base))
            .presigned(signing_config()?)
            .await
            .map_err(|_| anyhow!("Cannot sign R2 download"))?;
        Ok(grant(request))
    }

    async fn sign_put(
        &self,
        key: String,
        content_type: &str,
        sha256: Option<String>,
    ) -> Result<SignedRequest> {
        let request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            // A still-valid grant must not allow replacing completed media.
            .if_none_match("*")
            .content_type(content_type)
            .set_checksum_sha256(sha256)
            .presigned(signing_config()?)
            .await
            .map_err(|_| anyhow!("Cannot sign R2 upload"))?;
        Ok(grant(request))
    }

    pub async fn sign_upload(
        &self,
        key_base: &str,
        content_type: &str,
        sha256_hex: &str,
    ) -> Result<UploadUrls> {
        Ok(UploadUrls {
            original: self
                .sign_put(
                    original_key(key_base),
                    content_type,
                    Some(checksum(sha256_hex)?),
                )
                .await?,
            carousel: if content_type.starts_with("image/") {
                Some(
                    self.sign_put(carousel_key(key_base), "image/webp", None)
                        .await?,
                )
            } else {
                None
            },
            preview: self
                .sign_put(
                    thumbnail_key(key_base),
                    thumbnail_content_type(content_type),
                    None,
                )
                .await?,
        })
    }

    /// Only HEAD metadata crosses the server. The signed checksum enforces
    /// integrity on PUT, including at providers that omit the checksum on HEAD.
    pub async fn verify_upload(&self, key_base: &str, sha256_hex: &str, size: i64) -> Result<()> {
        let expected = checksum(sha256_hex)?;
        let original = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(original_key(key_base))
            .checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled)
            .send()
            .await
            .map_err(|_| anyhow!("Cannot verify original"))?;
        ensure!(
            size > 0 && original.content_length() == Some(size),
            "Original size mismatch"
        );
        if let Some(actual) = original.checksum_sha256() {
            ensure!(actual == expected, "Original checksum mismatch");
        }
        let preview = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(thumbnail_key(key_base))
            .send()
            .await
            .map_err(|_| anyhow!("Cannot verify preview"))?;
        ensure!(
            preview.content_length().unwrap_or_default() > 0,
            "Missing preview"
        );
        Ok(())
    }
}

// Reopen the file on every attempt. A bytes upload holds only the original
// allocation, shared by reference across attempts.
enum Body {
    Download,
    #[cfg(feature = "preview")]
    File(std::path::PathBuf),
    #[cfg(feature = "preview")]
    Bytes(Bytes),
}

async fn transfer(signed: &SignedRequest, body: Body) -> Result<reqwest::Response> {
    static CLIENT: tokio::sync::OnceCell<Client> = tokio::sync::OnceCell::const_new();
    let client = CLIENT
        .get_or_try_init(|| async {
            Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(3600))
                .build()
        })
        .await?;
    let url = Url::parse(&signed.url)?;
    ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))),
        "R2 requires HTTPS"
    );
    for attempt in 0..3 {
        let mut request = match &body {
            Body::Download => client.get(url.clone()).timeout(Duration::from_secs(120)),
            #[cfg(feature = "preview")]
            Body::File(path) => {
                let file = tokio::fs::File::open(path).await?;
                let size = file.metadata().await?.len();
                client
                    .put(url.clone())
                    .header(reqwest::header::CONTENT_LENGTH, size)
                    .body(reqwest::Body::wrap_stream(
                        tokio_util::io::ReaderStream::new(file),
                    ))
            }
            #[cfg(feature = "preview")]
            Body::Bytes(bytes) => client.put(url.clone()).body(bytes.clone()),
        };
        for (name, value) in &signed.headers {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return Ok(response);
                }
                if attempt == 2
                    || !(status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS)
                {
                    bail!("R2 transfer failed ({status})");
                }
            }
            Err(_) if attempt == 2 => bail!("R2 transfer failed"),
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(200 << attempt)).await;
    }
    unreachable!()
}

pub async fn download_signed(request: &SignedRequest) -> Result<Bytes> {
    transfer(request, Body::Download)
        .await?
        .bytes()
        .await
        .map_err(|_| anyhow!("Cannot read R2 download"))
}

#[cfg(feature = "preview")]
async fn upload_signed(urls: &UploadUrls, original: Body, preview: super::Preview) -> Result<()> {
    // Send the smaller previews before streaming a potentially large original.
    if let (Some(request), Some(bytes)) = (&urls.carousel, preview.carousel) {
        transfer(request, Body::Bytes(bytes.into())).await?;
    }
    transfer(&urls.preview, Body::Bytes(preview.thumbnail.into())).await?;
    transfer(&urls.original, original).await?;
    Ok(())
}

#[cfg(feature = "preview")]
pub async fn upload_signed_file(
    urls: &UploadUrls,
    path: &std::path::Path,
    preview: super::Preview,
) -> Result<()> {
    upload_signed(urls, Body::File(path.to_owned()), preview).await
}

#[cfg(feature = "preview")]
pub async fn upload_signed_bytes(
    urls: &UploadUrls,
    data: Bytes,
    preview: super::Preview,
) -> Result<()> {
    upload_signed(urls, Body::Bytes(data), preview).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::R2Config;
    use axum::{routing::get, Router};
    use sha2::{Digest, Sha256};

    async fn storage(app: Router) -> R2Client {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        R2Client::new(&R2Config {
            bucket: "media".into(),
            endpoint,
            access_key_id: "test".into(),
            secret_access_key: "secret".into(),
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn grants_bind_keys_headers_and_checksum() {
        let app = Router::new().route("/media/attempt/original", get(|| async { "original" }));
        let client = storage(app).await;
        let request = client.sign_download("attempt").await.unwrap();
        assert_eq!(download_signed(&request).await.unwrap(), "original");
        assert!(client
            .sign_upload("attempt", "image/png", "invalid")
            .await
            .is_err());
        let urls = client
            .sign_upload(
                "attempt",
                "video/mp4",
                &hex::encode(Sha256::digest("original")),
            )
            .await
            .unwrap();
        assert!(urls.carousel.is_none());
        for (request, key, content_type) in [
            (&urls.original, "original", "video/mp4"),
            (&urls.preview, "thumbnail", "image/gif"),
        ] {
            let url = Url::parse(&request.url).unwrap();
            assert_eq!(url.path(), format!("/media/attempt/{key}"));
            let params = url
                .query_pairs()
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(params["X-Amz-Expires"], LEASE_SECONDS.to_string());
            let headers = &params["X-Amz-SignedHeaders"];
            assert!(headers.contains("if-none-match"));
            assert!(headers.contains("content-type"));
            assert!(request
                .headers
                .contains(&("content-type".into(), content_type.into())));
            assert!(request
                .headers
                .contains(&("if-none-match".into(), "*".into())));
            assert_eq!(headers.contains("x-amz-checksum-sha256"), key == "original");
        }
        assert!(urls.original.headers.contains(&(
            "x-amz-checksum-sha256".into(),
            STANDARD.encode(Sha256::digest("original"))
        )));
    }

    #[tokio::test]
    async fn verify_both_objects_and_reject_bad_metadata() {
        let app = Router::new()
            .route(
                "/media/attempt/original",
                get(|| async {
                    (
                        [(
                            "x-amz-checksum-sha256",
                            STANDARD.encode(Sha256::digest("original")),
                        )],
                        "original",
                    )
                }),
            )
            .route("/media/attempt/thumbnail", get(|| async { "preview" }))
            .route("/media/incomplete/original", get(|| async { "original" }));
        let client = storage(app).await;
        let sha = hex::encode(Sha256::digest("original"));
        client.verify_upload("attempt", &sha, 8).await.unwrap();
        assert!(client.verify_upload("attempt", &sha, 7).await.is_err());
        assert!(client
            .verify_upload("attempt", &"00".repeat(32), 8)
            .await
            .is_err());
        assert!(client.verify_upload("incomplete", &sha, 8).await.is_err());
    }

    #[cfg(feature = "preview")]
    #[tokio::test]
    async fn retry_stream_and_reject_modified_file_without_leaking_grant() {
        use axum::{extract::State, http::HeaderMap, routing::put};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let app=Router::new()
            .route("/media/attempt/original",put(|State(calls):State<Arc<AtomicUsize>>, headers:HeaderMap, body:Bytes|async move {
                assert_eq!(headers["content-length"],body.len().to_string());
                if headers["x-amz-checksum-sha256"] != STANDARD.encode(Sha256::digest(&body)){
                    StatusCode::BAD_REQUEST
                } else if calls.fetch_add(1,Ordering::SeqCst)==0 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                }
            }))
            .route("/media/attempt/carousel",put(|headers:HeaderMap, body:Bytes|async move {
                assert_eq!(headers["content-type"],"image/webp");
                assert_eq!(body,"carousel");
            }))
            .route("/media/attempt/thumbnail",put(|headers:HeaderMap, body:Bytes|async move {
                assert_eq!(headers["content-type"],"image/webp");
                assert_eq!(body,"preview");
            })).with_state(calls.clone());
        let client = storage(app).await;
        let original = Bytes::from(vec![42; 65_536]);
        let urls = client
            .sign_upload(
                "attempt",
                "image/png",
                &hex::encode(Sha256::digest(&original)),
            )
            .await
            .unwrap();
        assert!(urls
            .carousel
            .as_ref()
            .unwrap()
            .url
            .contains("/attempt/carousel?"));
        let preview = || crate::Preview {
            content_type: "image/png",
            width: 1,
            height: 1,
            thumbnail: b"preview".to_vec(),
            carousel: Some(b"carousel".to_vec()),
        };
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &original).unwrap();
        upload_signed_file(&urls, file.path(), preview())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        upload_signed_bytes(&urls, original, preview())
            .await
            .unwrap();
        std::fs::write(file.path(), "changed").unwrap();
        let error = upload_signed_file(&urls, file.path(), preview())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("400"));
        assert!(!format!("{error:#?}").contains("X-Amz"));
    }
}
