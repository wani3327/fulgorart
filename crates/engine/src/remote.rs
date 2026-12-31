//! Only this client uses the optional tailnet proxy. Never redirect bearer requests.
use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use fulgorart_core::repository::*;
use reqwest::{Client, Url};
use serde::{de::DeserializeOwned, Serialize};
use std::{env, time::Duration};

pub struct RemoteRepository {
    client: Client,
    root: Url,
    token: String,
}

impl RemoteRepository {
    pub fn from_config(database: &fulgorart_core::config::Database) -> Result<Self> {
        Self::new(
            database
                .endpoint
                .as_deref()
                .context("remote database requires database.endpoint")?,
            env::var("FULGORART_WORKER_TOKEN").context("missing FULGORART_WORKER_TOKEN")?,
            env::var("FULGORART_WORKER_PROXY").ok().as_deref(),
        )
    }

    pub(crate) fn new(endpoint: &str, token: String, proxy: Option<&str>) -> Result<Self> {
        let url = Url::parse(endpoint).context("invalid worker endpoint")?;
        let loopback = url.host_str().is_some_and(|h| {
            matches!(h, "localhost" | "[::1]")
                || h.parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            url.scheme() == "https" || (loopback && proxy.is_none() && url.scheme() == "http"),
            "worker endpoint requires HTTPS outside loopback"
        );
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "expected worker server origin"
        );
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid FULGORART_WORKER_TOKEN"
        );
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(45));
        if let Some(proxy) = proxy {
            ensure!(
                proxy.starts_with("socks5h://"),
                "expected socks5h worker proxy"
            );
            builder = builder.proxy(
                reqwest::Proxy::all(proxy).map_err(|_| anyhow::anyhow!("invalid worker proxy"))?,
            );
        }
        Ok(Self {
            client: builder.build()?,
            root: url.join("api/v1/worker/")?,
            token,
        })
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: impl Serialize) -> Result<T> {
        let url = self.root.join(path)?;
        // Claim requests are never replayed. Only the winning token can replay a completion.
        let retry = matches!(path, "imports/complete" | "tags/complete");
        for attempt in 0..=1 {
            let response = self
                .client
                .post(url.clone())
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await;
            let last = attempt == 1 || !retry;
            match response {
                Ok(res) if res.status().is_success() => match res.json().await {
                    Ok(value) => return Ok(value),
                    Err(e) if last => return Err(e.without_url().into()),
                    Err(_) => {}
                },
                Ok(res) if last || !res.status().is_server_error() => {
                    let status = res.status();
                    let error = res
                        .json::<WorkerError>()
                        .await
                        .unwrap_or(WorkerError::Internal);
                    return Err(anyhow::Error::new(error)
                        .context(format!("worker {path} returned {status}")));
                }
                Err(e) if last => return Err(e.without_url().into()),
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        unreachable!()
    }
}

#[async_trait]
impl ImportRepository for RemoteRepository {
    async fn lookup_source_post(&self, r: SourceLookup) -> Result<bool> {
        self.post("sources/lookup", r).await
    }
    async fn check_completed_import(&self, r: ImportCheck) -> Result<Option<bool>> {
        self.post("imports/check", r).await
    }
    async fn claim_upload(&self, r: UploadRequest) -> Result<UploadClaim> {
        self.post("imports/claim", r).await
    }
    async fn complete_upload(&self, r: Lease) -> Result<()> {
        self.post("imports/complete", r).await
    }
    async fn release_upload(&self, r: Lease) -> Result<()> {
        self.post("imports/release", r).await
    }
    async fn renew_upload(&self, r: Lease) -> Result<()> {
        self.post("imports/renew", r).await
    }
}
#[async_trait]
impl TagRepository for RemoteRepository {
    async fn claim_tag_jobs(&self, r: u32) -> Result<Vec<TagJob>> {
        self.post("tags/claim", r).await
    }
    async fn complete_tag_job(&self, r: TagResult) -> Result<()> {
        self.post("tags/complete", r).await
    }
    async fn fail_tag_job(&self, r: TagFailure) -> Result<()> {
        self.post("tags/fail", r).await
    }
    async fn renew_tag_jobs(&self, r: Vec<Lease>) -> Result<Vec<TagJob>> {
        self.post("tags/renew", r).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_transport() {
        for endpoint in [
            "http://localhost:5000",
            "http://127.0.0.1",
            "http://[::1]",
            "https://host.ts.net",
        ] {
            assert!(RemoteRepository::new(endpoint, "token".into(), None).is_ok());
        }
        assert!(RemoteRepository::new(
            "http://localhost",
            "token".into(),
            Some("socks5h://127.0.0.1:1055")
        )
        .is_err());
        for endpoint in [
            "http://example.org",
            "http://localhost.evil.test",
            "https://user@host",
            "https://host/?secret",
            "file:///",
        ] {
            assert!(RemoteRepository::new(endpoint, "token".into(), None).is_err());
        }
    }

    #[tokio::test]
    async fn retry_lost_completion_but_never_replay_a_claim() -> Result<()> {
        use axum::{routing::post, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let app = Router::new()
            .route(
                "/api/v1/worker/imports/complete",
                post(move |Json(lease): Json<Lease>| async move {
                    assert_eq!(lease.id, 42);
                    assert_eq!(lease.token, "owner");
                    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                        ""
                    } else {
                        "null"
                    }
                }),
            )
            .route(
                "/api/v1/worker/tags/claim",
                post({
                    let calls = calls.clone();
                    move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        ""
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = RemoteRepository::new(
            &format!("http://{}", listener.local_addr()?),
            "worker".into(),
            None,
        )?;
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        client
            .complete_upload(Lease {
                id: 42,
                token: "owner".into(),
            })
            .await?;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(client.claim_tag_jobs(1).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok(())
    }
}
