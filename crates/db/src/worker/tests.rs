use super::*;

fn request(n: u32) -> UploadRequest {
    UploadRequest {
        check: ImportCheck {
            sha256: format!("{n:064x}"),
            post: ImportPost {
                source_type: "x".into(),
                source_post_id: "a".into(),
                source_post_url: "https://example.invalid/a".into(),
                author: Some(ImportAuthor {
                    source_author_id: "author".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        },
        filename: "photo".into(),
        width: 2,
        height: 3,
        file_size: 10,
        content_type: "image/png".into(),
        source_url: None,
    }
}

fn owned(claim: UploadClaim) -> Upload {
    let UploadClaim::Owned(upload) = claim else {
        panic!("expected claim")
    };
    upload
}

async fn connections() -> Result<(tempfile::TempDir, Db, Db)> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("gallery.sqlite");
    Ok((dir, Db::connect(&file).await?, Db::connect(&file).await?))
}

#[tokio::test]
async fn upload_race_stale_owner_release_and_idempotency() -> Result<()> {
    let (dir, a, b) = connections().await?;
    let (left, right) = tokio::join!(a.claim_upload(request(1)), b.claim_upload(request(1)));
    let first = match (left?, right?) {
        (UploadClaim::Owned(u), UploadClaim::Busy) | (UploadClaim::Busy, UploadClaim::Owned(u)) => {
            u
        }
        _ => panic!("exactly one winner"),
    };
    assert!(a.list_image_assets(1, 10).await?.is_empty());
    a.renew_upload(first.lease.clone()).await?;
    assert_eq!(
        a.upload_for_verification(&first.lease).await?,
        Some((first.key.clone(), request(1).check.sha256, 10))
    );
    sqlx::query("UPDATE image_asset SET upload_expires_at=unixepoch()")
        .execute(&a.pool)
        .await?;
    for err in [
        a.complete_upload(first.lease.clone()).await,
        a.release_upload(first.lease.clone()).await,
        a.renew_upload(first.lease.clone()).await,
    ] {
        assert_eq!(
            err.unwrap_err().downcast::<WorkerError>()?,
            WorkerError::Expired
        );
    }
    let second = owned(b.claim_upload(request(1)).await?);
    assert_eq!(first.lease.id, second.lease.id);
    assert_ne!(first.key, second.key);
    assert!(a.release_upload(first.lease.clone()).await.is_err());
    b.release_upload(second.lease.clone()).await?;
    let ro = Db::connect_read_only(&dir.path().join("gallery.sqlite")).await?;
    let lookup = SourceLookup {
        source_type: "x".into(),
        source_post_id: "a".into(),
    };
    assert!(!ro.lookup_source_post(lookup.clone()).await?);
    assert!(ro.claim_upload(request(2)).await.is_err());
    let third = owned(b.claim_upload(request(1)).await?);
    assert_ne!(third.key, second.key);
    assert!(a.complete_upload(first.lease).await.is_err());
    assert!(a.complete_upload(second.lease).await.is_err());
    b.complete_upload(third.lease.clone()).await?;
    assert!(ro.lookup_source_post(lookup).await?);
    assert!(a.upload_for_verification(&third.lease).await?.is_none());
    a.complete_upload(third.lease.clone()).await?;
    assert!(a.release_upload(third.lease).await.is_err());
    assert_eq!(a.get_pending_tag_jobs(10).await?.len(), 1);
    assert!(matches!(
        a.claim_upload(request(1)).await?,
        UploadClaim::Duplicate { promoted: false }
    ));
    sqlx::query("INSERT INTO abandoned_upload(s3_key_base) VALUES(?)")
        .bind(&third.key)
        .execute(&a.pool)
        .await?;
    sqlx::query("UPDATE abandoned_upload SET abandoned_at=0")
        .execute(&a.pool)
        .await?;
    let candidates: Vec<String> = sqlx::query_scalar("SELECT s3_key_base FROM cleanup_candidates")
        .fetch_all(&a.pool)
        .await?;
    assert_eq!(candidates.len(), 2);
    assert!(!candidates.contains(&third.key));
    Ok(())
}

#[tokio::test]
async fn independent_clients_get_disjoint_jobs_and_stale_completion_cannot_change_tags(
) -> Result<()> {
    let (_dir, a, b) = connections().await?;
    let (left, right) = tokio::join!(a.claim_upload(request(1)), b.claim_upload(request(2)));
    let (left, right) = (owned(left?), owned(right?));
    assert_ne!(left.key, right.key);
    a.complete_upload(left.lease).await?;
    b.complete_upload(right.lease).await?;
    let (l, r) = tokio::join!(a.claim_tag_jobs(1), b.claim_tag_jobs(1));
    let l = l?.pop().unwrap();
    let r = r?.pop().unwrap();
    assert_ne!(l.image_id, r.image_id);
    assert!(a.claim_tag_jobs(10).await?.is_empty());
    let renewed = a
        .renew_tag_jobs(vec![l.lease.clone(), r.lease.clone()])
        .await?;
    assert_eq!(renewed.len(), 2);
    assert_eq!(renewed[0].key, l.key);
    let failed = TagFailure {
        lease: r.lease.clone(),
        message: "bad image".into(),
    };
    b.fail_tag_job(failed.clone()).await?;
    a.fail_tag_job(failed).await?;
    sqlx::query("UPDATE tag_job SET claim_expires_at=0 WHERE status='running'")
        .execute(&a.pool)
        .await?;
    assert!(a
        .renew_tag_jobs(vec![l.lease.clone(), r.lease])
        .await?
        .is_empty());
    let retry = b.claim_tag_jobs(5).await?;
    assert_eq!(retry.len(), 1);
    let retry = &retry[0];
    assert_eq!(retry.lease.id, l.lease.id);
    let tag = a.insert_tag("manual", None).await?;
    a.insert_image_tag(l.image_id, tag.id, "manual", None)
        .await?;
    let prediction = |name: &str| Prediction {
        name: name.to_string(),
        category: "general".into(),
        score: 0.8,
    };
    b.complete_tag_job(TagResult {
        lease: retry.lease.clone(),
        predictions: vec![prediction("manual"), prediction("sky")],
    })
    .await?;
    assert!(a
        .complete_tag_job(TagResult {
            lease: l.lease,
            predictions: vec![prediction("bad")]
        })
        .await
        .is_err());
    a.complete_tag_job(TagResult {
        lease: retry.lease.clone(),
        predictions: vec![],
    })
    .await?;
    let details = a.image_tag_details(l.image_id).await?;
    assert_eq!(details.len(), 2);
    assert!(details
        .iter()
        .any(|t| t.name == "manual" && t.source == "manual" && t.score.is_none()));
    assert!(details
        .iter()
        .any(|t| t.name == "sky" && t.source == "wd14"));
    assert!(a.claim_tag_jobs(10).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn migration_recovers_legacy_jobs_and_preserves_assets() -> Result<()> {
    let db = Db {
        pool: sqlx::SqlitePool::connect("sqlite::memory:").await?,
    };
    let migrations = sqlx::migrate!();
    for migration in migrations.iter().filter(|m| m.version < 6) {
        sqlx::raw_sql(&migration.sql).execute(&db.pool).await?;
    }
    sqlx::raw_sql(
        "INSERT INTO image_asset(id,sha256,s3_key_base) VALUES(1,'done','original'),(2,'running','second'),(3,'trash','third');
         INSERT INTO tag_job(image_id,status) VALUES(1,'tagged'),(2,'running'),(3,'uploaded');
         INSERT INTO tag(name) VALUES('manual');
         INSERT INTO image_tag(image_id,tag_id) VALUES(1,1);
         UPDATE image_asset SET deleted_at=datetime('now') WHERE id=3;").execute(&db.pool).await?;
    let mut video = request(4);
    video.content_type = "video/webm".into();
    sqlx::query("INSERT INTO image_asset(id,sha256,s3_key_base,content_type) VALUES(4,?,'legacy','video/webm')")
        .bind(&video.check.sha256).execute(&db.pool).await?;
    sqlx::query("INSERT INTO tag_job(image_id,status) VALUES(4,'uploading')")
        .execute(&db.pool)
        .await?;
    sqlx::raw_sql(include_str!("../../migrations/006_worker_leases.sql"))
        .execute(&db.pool)
        .await?;
    assert_eq!(
        db.get_image_asset_by_id(1).await?.unwrap().s3_key_base,
        "original"
    );
    assert_eq!(db.get_image_tags(1).await?[0].name, "manual");
    let upload = owned(db.claim_upload(video).await?);
    assert_ne!(upload.key, "legacy");
    assert_eq!(upload.lease.id, 4);
    db.complete_upload(upload.lease).await?;
    assert!(db
        .image_metadata(4, false)
        .await?
        .unwrap()
        .1
        .status
        .is_none());
    sqlx::query("INSERT INTO tag_job(image_id,status) VALUES(4,'uploaded')")
        .execute(&db.pool)
        .await?;
    let jobs = db.claim_tag_jobs(10).await?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].image_id, 2);
    Ok(())
}

#[tokio::test]
async fn partial_source_retries_until_all_positions_are_complete() -> Result<()> {
    let (_dir, a, b) = connections().await?;
    let lookup = SourceLookup {
        source_type: "x".into(),
        source_post_id: "a".into(),
    };
    let at = |index| {
        let mut req = request(index + 1);
        req.check.post.position = Some(MediaPosition {
            index,
            count: Some(4),
        });
        req
    };
    assert!(a.claim_upload(at(4)).await.is_err());
    let first = owned(a.claim_upload(at(0)).await?);
    a.complete_upload(first.lease).await?;
    assert!(!b.lookup_source_post(lookup.clone()).await?);

    // Positions one and two duplicate the same asset attributed to a higher priority source.
    let mut other = request(2);
    other.check.post.source_type = "pixiv".into();
    let duplicate = owned(b.claim_upload(other).await?);
    b.complete_upload(duplicate.lease).await?;
    assert_eq!(a.check_completed_import(at(1).check).await?, Some(false));
    let mut repeated = at(2);
    repeated.check.sha256 = at(1).check.sha256;
    assert!(matches!(
        a.claim_upload(repeated).await?,
        UploadClaim::Duplicate { promoted: false }
    ));
    assert!(!b.lookup_source_post(lookup.clone()).await?);
    let last = owned(a.claim_upload(at(3)).await?);
    assert!(!b.lookup_source_post(lookup.clone()).await?);
    a.complete_upload(last.lease).await?;
    assert!(b.lookup_source_post(lookup).await?);
    Ok(())
}

#[tokio::test]
async fn superseded_job_cannot_renew_or_finish() -> Result<()> {
    let (_dir, a, b) = connections().await?;
    let upload = owned(a.claim_upload(request(1)).await?);
    let image = upload.lease.id;
    a.complete_upload(upload.lease).await?;
    assert!(b.insert_tag_job(image).await.is_err());
    let old = a.claim_tag_jobs(1).await?.pop().unwrap();
    assert!(b.insert_tag_job(image).await.is_err());

    // Simulate a legacy writer which ignored the active job.
    sqlx::query("INSERT INTO tag_job(image_id,status) VALUES(?, 'uploaded')")
        .bind(image)
        .execute(&b.pool)
        .await?;
    let new = b.claim_tag_jobs(1).await?.pop().unwrap();
    b.complete_tag_job(TagResult {
        lease: new.lease,
        predictions: vec![Prediction {
            name: "sky".into(),
            category: "general".into(),
            score: 0.9,
        }],
    })
    .await?;
    assert!(a.renew_tag_jobs(vec![old.lease.clone()]).await?.is_empty());
    assert!(a
        .complete_tag_job(TagResult {
            lease: old.lease,
            predictions: vec![]
        })
        .await
        .is_err());
    assert_eq!(a.get_image_tags(image).await?[0].name, "sky");
    b.insert_tag_job(image).await?;
    Ok(())
}

#[tokio::test]
async fn empty_post_is_unknown_and_corrected_media_supersedes_failed_attempt() -> Result<()> {
    let (_dir, a, b) = connections().await?;
    sqlx::query("INSERT INTO post(source_type,source_post_id,source_post_url) VALUES('x','a','')")
        .execute(&a.pool)
        .await?;
    let lookup = SourceLookup {
        source_type: "x".into(),
        source_post_id: "a".into(),
    };
    assert!(!b.lookup_source_post(lookup.clone()).await?);
    let at_zero = |n| {
        let mut req = request(n);
        req.check.post.position = Some(MediaPosition {
            index: 0,
            count: Some(1),
        });
        req
    };
    let bad = owned(a.claim_upload(at_zero(1)).await?);
    a.release_upload(bad.lease).await?;
    assert!(!b.lookup_source_post(lookup.clone()).await?);
    let good = owned(a.claim_upload(at_zero(2)).await?);
    a.complete_upload(good.lease).await?;
    assert!(b.lookup_source_post(lookup).await?);
    Ok(())
}

#[tokio::test]
async fn empty_trash_keeps_source_positions_without_blocking_the_same_bytes_elsewhere() -> Result<()>
{
    let (_dir, db, reader) = connections().await?;
    let lookup = |source: &str| SourceLookup {
        source_type: source.into(),
        source_post_id: "a".into(),
    };
    let page = |index| {
        let mut req = request(index + 1);
        req.check.post.position = Some(MediaPosition {
            index,
            count: Some(2),
        });
        req
    };
    let first = owned(db.claim_upload(page(0)).await?);
    let id = first.lease.id;
    db.complete_upload(first.lease).await?;
    let tag = db.insert_tag("cat", None).await?;
    db.add_manual_tag(id, tag.id).await?;

    // A higher-priority duplicate maps the same asset to a second post.
    let mut other = page(0);
    other.check.post.source_type = "pixiv".into();
    other.check.post.position.as_mut().unwrap().count = Some(1);
    assert_eq!(db.check_completed_import(other.check).await?, Some(true));
    assert!(db.set_trashed(id, true).await?);
    assert!(db.empty_trash(&[id]).await?);
    assert!(reader.image_metadata(id, true).await?.is_none());
    assert!(reader.image_tag_details(id).await?.is_empty());
    assert!(reader.get_pending_tag_jobs(10).await?.is_empty());
    assert_eq!(reader.pending_trash_deletes().await?, [first.key]);
    assert!(reader.lookup_source_post(lookup("pixiv")).await?);
    assert!(!reader.lookup_source_post(lookup("x")).await?);
    assert!(reader
        .get_post_by_source("x", "a")
        .await?
        .unwrap()
        .author_id
        .is_some());

    let mut changed = page(0);
    changed.check.sha256 = request(3).check.sha256;
    assert_eq!(
        reader.check_completed_import(changed.check.clone()).await?,
        Some(false)
    );
    assert!(matches!(
        db.claim_upload(changed).await?,
        UploadClaim::Duplicate { promoted: false }
    ));
    let second = owned(db.claim_upload(page(1)).await?);
    db.complete_upload(second.lease).await?;
    assert!(reader.lookup_source_post(lookup("x")).await?);

    let mut unrelated = page(0);
    unrelated.check.post.source_post_id = "another".into();
    let fresh = owned(db.claim_upload(unrelated).await?);
    assert_ne!(fresh.lease.id, id);
    db.complete_upload(fresh.lease).await?;
    assert_eq!(
        reader.check_completed_import(page(0).check).await?,
        Some(false)
    );
    assert!(reader.lookup_source_post(lookup("x")).await?);
    Ok(())
}

#[tokio::test]
async fn purge_rechecks_confirmation_and_protects_shared_legacy_keys() -> Result<()> {
    let (_dir, db, other) = connections().await?;
    let upload = owned(db.claim_upload(request(1)).await?);
    let first = upload.lease.id;
    db.complete_upload(upload.lease).await?;
    let second = db
        .insert_image_asset(
            None,
            "legacy",
            &format!("r2://{}", upload.key),
            None,
            None,
            None,
            "image/jpeg",
            None,
        )
        .await?
        .id;
    db.set_trashed(first, true).await?;
    let confirmed = db.trash_ids().await?;
    other.set_trashed(first, false).await?;
    other.set_trashed(second, true).await?;
    assert!(!db.empty_trash(&confirmed).await?);
    assert_eq!(db.trash_ids().await?, [second]);
    assert!(db.empty_trash(&[second]).await?);
    assert!(db.pending_trash_deletes().await?.is_empty());
    assert!(db.get_image_asset_by_id(first).await?.is_some());
    db.set_trashed(first, true).await?;
    assert!(db.empty_trash(&[first]).await?);
    assert_eq!(db.pending_trash_deletes().await?, [upload.key]);
    assert!(
        other
            .lookup_source_post(SourceLookup {
                source_type: "x".into(),
                source_post_id: "a".into()
            })
            .await?
    );
    Ok(())
}
