use super::R2Client;
use aws_sdk_s3::types::{ChecksumMode, ChecksumType};
use base64::Engine;
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq)]
pub enum Check {
    Verified,
    SizeOnly,
    Nonempty,
    Issue(String),
    Error(String),
}

fn failure(status: Option<u16>) -> Check {
    match status {
        Some(404) => Check::Issue("missing".into()),
        Some(code) => Check::Error(format!("http={code}")),
        None => Check::Error("request failed".into()),
    }
}

fn compare(size: i64, hash: Option<String>, expected: Option<(i64, &str)>) -> Check {
    if size == 0 {
        return Check::Issue("empty".into());
    }
    match expected {
        None => Check::Nonempty,
        Some((n, _)) if n != size => {
            Check::Issue(format!("size_mismatch expected={n} actual={size}"))
        }
        Some((_, digest)) => match hash {
            None => Check::SizeOnly,
            Some(value) if value.eq_ignore_ascii_case(digest) => Check::Verified,
            _ => Check::Issue("hash_mismatch".into()),
        },
    }
}

impl R2Client {
    pub async fn check_object(
        &self,
        key: &str,
        expected: Option<(i64, &str)>,
        full: bool,
    ) -> Check {
        if full && expected.is_some() {
            let mut body = match self
                .client
                .get_object()
                .bucket(&self.bucket)
                .key(key)
                .send()
                .await
            {
                Ok(response) => response.body,
                Err(err) => return failure(err.raw_response().map(|r| r.status().as_u16())),
            };
            let mut hash = Sha256::new();
            let mut size = 0;
            while let Some(chunk) = body.next().await {
                let Ok(bytes) = chunk else {
                    return Check::Error("download failed".into());
                };
                hash.update(&bytes);
                size += bytes.len() as i64;
            }
            return compare(size, Some(hex::encode(hash.finalize())), expected);
        }
        let head = || self.client.head_object().bucket(&self.bucket).key(key);
        let result = if expected.is_some() {
            match head().checksum_mode(ChecksumMode::Enabled).send().await {
                Err(e)
                    if matches!(
                        e.raw_response().map(|r| r.status().as_u16()),
                        Some(400 | 501)
                    ) =>
                {
                    head().send().await
                }
                other => other,
            }
        } else {
            head().send().await
        };
        let obj = match result {
            Ok(obj) => obj,
            Err(err) => return failure(err.raw_response().map(|r| r.status().as_u16())),
        };
        let Some(size) = obj.content_length() else {
            return Check::Error("missing content length".into());
        };
        let hash = match obj.checksum_sha256() {
            Some(s)
                if expected.is_some()
                    && obj.checksum_type() != Some(&ChecksumType::Composite)
                    && !s.contains('-') =>
            {
                match base64::engine::general_purpose::STANDARD.decode(s) {
                    Ok(bytes) if bytes.len() == 32 => Some(hex::encode(bytes)),
                    _ => return Check::Error("invalid checksum".into()),
                }
            }
            _ => None,
        };
        compare(size, hash, expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguish_checks_and_request_errors() {
        let expected = Some((3, "abc"));
        assert_eq!(compare(3, None, expected), Check::SizeOnly);
        assert_eq!(compare(3, Some("abc".into()), expected), Check::Verified);
        assert!(matches!(
            compare(3, Some("xyz".into()), expected),
            Check::Issue(_)
        ));
        assert!(matches!(compare(2, None, expected), Check::Issue(_)));
        assert!(matches!(compare(0, None, None), Check::Issue(_)));
        assert_eq!(compare(1, None, None), Check::Nonempty);
        assert!(matches!(failure(Some(404)), Check::Issue(_)));
        assert!(matches!(failure(Some(403)), Check::Error(_)));
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use crate::R2Config;
    use axum::{routing::get, Router};

    #[tokio::test]
    async fn head_and_streamed_originals() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/bucket/object",
            get(|| async {
                (
                    [(
                        "x-amz-checksum-sha256",
                        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
                    )],
                    "abc",
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = R2Client::new(&R2Config {
            bucket: "bucket".into(),
            endpoint,
            access_key_id: "test".into(),
            secret_access_key: "test".into(),
        })
        .await
        .unwrap();
        let digest = hex::encode(Sha256::digest(b"abc"));
        for full in [false, true] {
            assert_eq!(
                client
                    .check_object("object", Some((3, &digest)), full)
                    .await,
                Check::Verified
            );
        }
        assert_eq!(
            client.check_object("missing", None, false).await,
            Check::Issue("missing".into())
        );
        server.abort();
    }
}
