//! Tagging job leases and results.
use super::*;

async fn finish(
    conn: &mut SqliteConnection,
    lease: &Lease,
    status: &str,
    error: Option<&str>,
) -> Result<Option<i64>> {
    let (image, previous, expired, trashed) =
        sqlx::query_as::<_, (i64, String, Option<bool>, bool)>(
            "SELECT image_id,status,claim_expires_at<=unixepoch(),a.deleted_at IS NOT NULL
         FROM tag_job j JOIN image_asset a ON a.id=j.image_id
         WHERE j.id=? AND j.claim_token=?
           AND j.id=(SELECT MAX(id) FROM tag_job WHERE image_id=j.image_id)",
        )
        .bind(lease.id)
        .bind(&lease.token)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(WorkerError::Conflict)?;
    if previous == status {
        return Ok(None);
    }
    ensure!(previous == "running" && !trashed, WorkerError::Conflict);
    ensure!(expired == Some(false), WorkerError::Expired);
    sqlx::query("UPDATE tag_job SET status=?,error=?,claim_expires_at=NULL,updated_at=datetime('now') WHERE id=?")
        .bind(status)
        .bind(error)
        .bind(lease.id)
        .execute(conn).await?;
    Ok(Some(image))
}

#[async_trait]
impl TagRepository for Db {
    async fn claim_tag_jobs(&self, limit: u32) -> Result<Vec<TagJob>> {
        ensure!((1..=MAX_BATCH).contains(&limit), WorkerError::Invalid);
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query_as::<_, (i64, i64)>(
            "UPDATE tag_job SET status='running',claim_expires_at=unixepoch()+?,updated_at=datetime('now'),error=NULL
             WHERE id IN (
                SELECT j.id FROM tag_job j JOIN image_asset a ON a.id=j.image_id
                 WHERE (j.status='uploaded' OR (j.status='running' AND COALESCE(j.claim_expires_at,0)<=unixepoch()))
                   AND a.deleted_at IS NULL AND a.upload_expires_at IS NULL AND a.content_type NOT LIKE 'video/%'
                   AND j.id=(SELECT MAX(id) FROM tag_job WHERE image_id=j.image_id)
                 ORDER BY j.id LIMIT ?
             ) RETURNING id,image_id")
            .bind(LEASE_SECONDS)
            .bind(limit)
            .fetch_all(&mut *tx).await?;
        let mut jobs = Vec::with_capacity(rows.len());
        for (id, image_id) in rows {
            let token = random_id()?;
            let key = sqlx::query_scalar(
                "UPDATE tag_job SET claim_token=? WHERE id=? RETURNING (SELECT s3_key_base FROM image_asset WHERE id=?)")
                .bind(&token)
                .bind(id)
                .bind(image_id)
                .fetch_one(&mut *tx).await?;
            jobs.push(TagJob {
                lease: Lease { id, token },
                image_id,
                key,
                download: None,
            });
        }
        tx.commit().await?;
        Ok(jobs)
    }

    async fn complete_tag_job(&self, result: TagResult) -> Result<()> {
        let mut tx = self.writer().await?;
        if let Some(image) = finish(&mut tx, &result.lease, "tagged", None).await? {
            sqlx::query("DELETE FROM image_tag WHERE image_id=? AND source='wd14'")
                .bind(image)
                .execute(&mut *tx)
                .await?;
            for p in result.predictions {
                let tag: i64 = sqlx::query_scalar(
                    "INSERT INTO tag(name,category) VALUES(?,?) ON CONFLICT(name) DO UPDATE SET
                     category=COALESCE(tag.category,excluded.category) RETURNING id",
                )
                .bind(p.name)
                .bind(p.category)
                .fetch_one(&mut *tx)
                .await?;
                crate::recognition::automatic(&mut tx, image, tag, "wd14", Some(p.score)).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn fail_tag_job(&self, failure: TagFailure) -> Result<()> {
        let mut tx = self.writer().await?;
        finish(&mut tx, &failure.lease, "failed", Some(&failure.message)).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn renew_tag_jobs(&self, leases: Vec<Lease>) -> Result<Vec<TagJob>> {
        ensure!(leases.len() <= MAX_BATCH as usize, WorkerError::Invalid);
        let mut tx = self.pool.begin().await?;
        let mut jobs = Vec::with_capacity(leases.len());
        for lease in leases {
            let renewed = sqlx::query_as::<_, (i64, String)>(
                "UPDATE tag_job SET claim_expires_at=unixepoch()+?
                 WHERE id=? AND claim_token=? AND status='running' AND claim_expires_at>unixepoch()
                   AND id=(SELECT MAX(j.id) FROM tag_job j WHERE j.image_id=tag_job.image_id)
                   AND EXISTS(SELECT 1 FROM image_asset WHERE id=tag_job.image_id AND deleted_at IS NULL)
                 RETURNING image_id,(SELECT s3_key_base FROM image_asset WHERE id=tag_job.image_id)")
                .bind(LEASE_SECONDS)
                .bind(lease.id)
                .bind(&lease.token)
                .fetch_optional(&mut *tx).await?;
            if let Some((image_id, key)) = renewed {
                jobs.push(TagJob {
                    lease,
                    image_id,
                    key,
                    download: None,
                });
            }
        }
        tx.commit().await?;
        Ok(jobs)
    }
}
