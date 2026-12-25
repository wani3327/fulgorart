use super::*;
use reqwest::Client;
use serde_json::json;

#[test]
fn only_trust_tls_from_explicit_peer() {
    let external = "192.0.2.1".parse().unwrap();
    let local = "127.0.0.1".parse().unwrap();
    let mut headers = HeaderMap::new();
    assert!(secure_peer(local, None, &headers));
    assert!(!secure_peer(external, None, &headers));
    assert!(!secure_peer(external, Some(external), &headers));
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    assert!(!secure_peer(external, None, &headers));
    assert!(!secure_peer(local, Some(external), &headers));
    assert!(secure_peer(external, Some(external), &headers));
    headers.append("x-forwarded-proto", "http".parse().unwrap());
    assert!(!secure_peer(external, Some(external), &headers));
}

async fn serve(state: AppState, enabled: bool) -> String {
    let routes = if enabled {
        worker_routes(Auth {
            token: "secret".into(),
            proxy: None,
        })
    } else {
        Router::new()
    };
    let app = crate::router(state, routes);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    base
}

#[tokio::test]
async fn auth_and_claim_boundaries() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut state = crate::tests::test_state().await;
    state.db = fulgorart_db::Db::connect(&dir.path().join("gallery.db")).await?;
    state.config.password = Some("browser".into());
    let client = Client::builder().no_proxy().build()?;
    let disabled = serve(state.clone(), false).await;
    let claim = |base: &str| {
        client
            .post(format!("{base}/api/v1/worker/tags/claim"))
            .json(&1)
    };
    assert_eq!(
        claim(&disabled)
            .bearer_auth("secret")
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let base = serve(state.clone(), true).await;
    assert_eq!(
        client
            .get(format!("{base}/style.css"))
            .bearer_auth("secret")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/style.css"))
            .basic_auth("", Some("browser"))
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    for request in [
        claim(&base),
        claim(&base).basic_auth("", Some("browser")),
        claim(&base).bearer_auth("wrong"),
    ] {
        let denied = request.send().await?;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            denied.json::<WorkerError>().await?,
            WorkerError::Unauthorized
        );
    }
    let call = |path: &str| {
        client
            .post(format!("{base}/api/v1/worker/{path}"))
            .bearer_auth("secret")
    };
    for body in [json!(0), json!(MAX_BATCH + 1), json!("malformed")] {
        let res = call("tags/claim").json(&body).send().await?;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(res.json::<WorkerError>().await?, WorkerError::Invalid);
    }
    let mut payload = json!({"check":{"sha256":"aa".repeat(32),"post":{"source_type":"local","source_post_id":"id","source_post_url":"local:id"}},"filename":"test","width":1,"height":1,"file_size":128,"content_type":"image/svg+xml"});
    assert_eq!(
        call("imports/claim").json(&payload).send().await?.status(),
        StatusCode::BAD_REQUEST
    );
    payload["content_type"] = json!("image/png");
    payload["filename"] = json!("x".repeat(1025));
    assert_eq!(
        call("imports/claim").json(&payload).send().await?.status(),
        StatusCode::BAD_REQUEST
    );
    payload["filename"] = json!("test");
    let res = call("imports/claim").json(&payload).send().await?;
    assert_eq!(res.headers()["cache-control"], "no-store");
    let UploadClaim::Owned(upload) = res.json().await? else {
        panic!("expected grant")
    };
    assert!(upload
        .urls
        .unwrap()
        .original
        .url
        .contains("X-Amz-Signature"));
    assert!(matches!(
        call("imports/claim")
            .json(&payload)
            .send()
            .await?
            .json()
            .await?,
        UploadClaim::Busy
    ));
    let invalid = Lease {
        id: upload.lease.id,
        token: "aa".repeat(32),
    };
    for action in ["complete", "renew", "release"] {
        let res = call(&format!("imports/{action}"))
            .json(&invalid)
            .send()
            .await?;
        assert_eq!(res.status(), StatusCode::CONFLICT);
        assert_eq!(res.json::<WorkerError>().await?, WorkerError::Conflict);
    }
    call("imports/renew")
        .json(&upload.lease)
        .send()
        .await?
        .error_for_status()?;
    state.db.complete_upload(upload.lease.clone()).await?;
    // A retried completion must not touch R2 again.
    call("imports/complete")
        .json(&upload.lease)
        .send()
        .await?
        .error_for_status()?;
    let jobs = claim(&base)
        .bearer_auth("secret")
        .send()
        .await?
        .json::<Vec<TagJob>>()
        .await?;
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0]
        .download
        .as_ref()
        .unwrap()
        .url
        .contains("/original?"));
    let leases = vec![jobs[0].lease.clone()];
    let renewed = call("tags/renew")
        .json(&leases)
        .send()
        .await?
        .json::<Vec<TagJob>>()
        .await?;
    assert_eq!(renewed.len(), 1);
    assert!(renewed[0].download.is_some());
    let mut result =
        json!({"lease":leases[0],"predictions":[{"name":"sky","category":"general","score":1.2}]});
    assert_eq!(
        call("tags/complete").json(&result).send().await?.status(),
        StatusCode::BAD_REQUEST
    );
    // Exercise both the old 4096 prediction limit and the 2 MiB request limit.
    let labels = (0..5000).map(|i| json!({"name":format!("{}_{i}", "a".repeat(380)), "category":"general","score":0.8})).collect();
    result["predictions"] = serde_json::Value::Array(labels);
    for _ in 0..2 {
        call("tags/complete")
            .json(&result)
            .send()
            .await?
            .error_for_status()?;
    }
    assert_eq!(state.db.get_image_tags(upload.lease.id).await?.len(), 5000);
    Ok(())
}
