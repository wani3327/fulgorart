//! SQLite worker transactions. A write must be the first statement to avoid a
//! deferred transaction upgrading a stale read snapshot (SQLITE_BUSY).
use super::{compress_json, Db};
use anyhow::{ensure, Result};
use async_trait::async_trait;
use fulgorart_core::repository::*;
use sqlx::{Sqlite, SqliteConnection, Transaction};

fn random_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(hex::encode(bytes))
}

fn validate(check: &ImportCheck) -> Result<()> {
    if let Some(position) = &check.post.position {
        ensure!(
            position.count.is_none_or(|count| position.index < count),
            WorkerError::Invalid
        );
    }
    let source = check.post.source_type.trim();
    ensure!(
        !source.is_empty()
            && !source.contains(['/', '\\'])
            && !matches!(source, "." | "..")
            && !check.post.source_post_id.trim().is_empty()
            && check.sha256.len() == 64
            && check
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        WorkerError::Invalid
    );
    Ok(())
}

impl Db {
    // SQLx 0.7 begins deferred transactions. This zero-row write obtains the
    // reserved lock up front and uses SQLite's bounded busy handler.
    pub(crate) async fn writer(&self) -> Result<Transaction<'_, Sqlite>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE image_asset SET id=id WHERE 0")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// Resolve the only keys that the API may verify on completion. The final
    /// mutation rechecks ownership after the out-of-transaction storage calls.
    pub async fn upload_for_verification(
        &self,
        lease: &Lease,
    ) -> Result<Option<(String, String, i64)>> {
        let mut conn = self.pool.acquire().await?;
        active_upload(&mut conn, lease).await
    }
}

async fn active_upload(
    conn: &mut SqliteConnection,
    lease: &Lease,
) -> Result<Option<(String, String, i64)>> {
    let (key, sha, size, expired) = sqlx::query_as::<_, (String, String, i64, Option<bool>)>(
        "SELECT s3_key_base, sha256, file_size, upload_expires_at <= unixepoch()
         FROM image_asset WHERE id=? AND upload_token=?",
    )
    .bind(lease.id)
    .bind(&lease.token)
    .fetch_optional(conn)
    .await?
    .ok_or(WorkerError::Conflict)?;
    match expired {
        None => Ok(None),
        Some(true) => Err(WorkerError::Expired.into()),
        Some(false) => Ok(Some((key, sha, size))),
    }
}

// Called under the reserved lock. Preserve existing post metadata on duplicates.
async fn post_id(
    conn: &mut SqliteConnection,
    post: &ImportPost,
    compressed: Option<Vec<u8>>,
) -> Result<i64> {
    if let Some(id) =
        sqlx::query_scalar("SELECT id FROM post WHERE source_type=? AND source_post_id=?")
            .bind(&post.source_type)
            .bind(&post.source_post_id)
            .fetch_optional(&mut *conn)
            .await?
    {
        return Ok(id);
    }
    let author: Option<i64> = if let Some(a) = &post.author {
        Some(sqlx::query_scalar(
            "INSERT INTO author(source_type,source_author_id,name,url,profile_url) VALUES(?,?,?,?,?)
             ON CONFLICT(source_type,source_author_id) DO UPDATE SET
                name=COALESCE(excluded.name,author.name),url=COALESCE(excluded.url,author.url),
                profile_url=COALESCE(excluded.profile_url,author.profile_url),updated_at=datetime('now')
             RETURNING id")
            .bind(&post.source_type)
            .bind(&a.source_author_id)
            .bind(&a.name)
            .bind(&a.url)
            .bind(&a.profile_url)
            .fetch_one(&mut *conn).await?)
    } else {
        None
    };
    let insert = sqlx::query_scalar(
        "INSERT INTO post(source_type,source_post_id,source_post_url,author_id,title,caption,uploaded_at,raw_json)
         VALUES (?,?,?,?,?,?,?,?) RETURNING id")
        .bind(&post.source_type)
        .bind(&post.source_post_id)
        .bind(&post.source_post_url)
        .bind(author)
        .bind(&post.title)
        .bind(&post.caption)
        .bind(&post.posted_at);
    let insert = match compressed {
        Some(bytes) if bytes.len() < post.raw_json.as_ref().map_or(0, String::len) => {
            insert.bind(bytes)
        }
        _ => insert.bind(&post.raw_json),
    };
    Ok(insert.fetch_one(conn).await?)
}

async fn promote(conn: &mut SqliteConnection, id: i64, post: i64) -> Result<bool> {
    Ok(sqlx::query(
        "UPDATE image_asset SET post_id=?,updated_at=datetime('now')
         WHERE id=? AND EXISTS (
            SELECT 1 FROM post old JOIN post incoming ON incoming.id=?
            WHERE old.id=image_asset.post_id AND (
                (lower(incoming.source_type)='fanbox' AND lower(old.source_type)='pixiv')
                OR (lower(incoming.source_type) IN ('fanbox','pixiv') AND lower(old.source_type) IN ('x','twitter'))
            )
         )")
        .bind(post)
        .bind(id)
        .bind(post)
        .execute(conn).await?.rows_affected() == 1)
}

async fn abandon(conn: &mut SqliteConnection, id: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO abandoned_upload(s3_key_base) SELECT s3_key_base FROM image_asset WHERE id=? AND s3_key_base != ''
         ON CONFLICT(s3_key_base) DO UPDATE SET abandoned_at=unixepoch()")
        .bind(id)
        .execute(conn).await?;
    Ok(())
}

async fn link_media(
    conn: &mut SqliteConnection,
    post: i64,
    image: i64,
    position: Option<&MediaPosition>,
) -> Result<()> {
    if let Some(position) = position {
        sqlx::query(
            "INSERT INTO post_media(post_id, position, expected_count, image_id) VALUES (?, ?, ?, ?)
             ON CONFLICT(post_id, position) DO UPDATE SET
               expected_count = COALESCE(excluded.expected_count, post_media.expected_count),
               image_id = excluded.image_id",
        )
        .bind(post)
        .bind(position.index)
        .bind(position.count)
        .bind(image)
        .execute(conn)
        .await?;
    }
    Ok(())
}

// An incomplete post may be retried after some of its pages were purged.
// Check the source position before linking a duplicate or claiming new bytes.
async fn purged_position(conn: &mut SqliteConnection, post: &ImportPost) -> Result<bool> {
    let Some(position) = &post.position else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM post p JOIN post_media m ON m.post_id=p.id
         WHERE p.source_type=? AND p.source_post_id=? AND m.position=? AND m.image_id IS NULL)",
    )
    .bind(&post.source_type)
    .bind(&post.source_post_id)
    .bind(position.index)
    .fetch_one(conn)
    .await?)
}

#[async_trait]
impl ImportRepository for Db {
    async fn lookup_source_post(&self, request: SourceLookup) -> Result<bool> {
        // Read-only dry runs may be pointed at a database before migration 006.
        let (tracks_media, tracks_purges): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='post_media'),
                    EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='purged_legacy_post')",
        )
        .fetch_one(&self.pool)
        .await?;
        let purged = if tracks_purges {
            "OR EXISTS (SELECT 1 FROM purged_legacy_post WHERE post_id=p.id)"
        } else {
            ""
        };
        let legacy = format!(
            "(EXISTS (SELECT 1 FROM image_asset WHERE post_id=p.id) {purged})
                      AND NOT EXISTS (SELECT 1 FROM image_asset a JOIN tag_job j ON j.image_id=a.id
                                      WHERE a.post_id=p.id AND j.status='uploading')"
        );
        // For tracked posts, a corrected download can replace a failed asset at a
        // given position. Only current links matter, not abandoned attempts.
        let known = if tracks_media {
            format!(
                "COALESCE((
                    SELECT MAX(m.expected_count) IS NOT NULL
                        AND COUNT(*) = MAX(m.expected_count) AND COUNT(a.upload_expires_at) = 0
                    FROM post_media m LEFT JOIN image_asset a ON a.id=m.image_id
                    WHERE m.post_id=p.id GROUP BY m.post_id
                ), ({legacy}))"
            )
        } else {
            legacy
        };
        let sql = format!("SELECT EXISTS(SELECT 1 FROM post p WHERE source_type=? AND source_post_id=? AND ({known}))");
        Ok(sqlx::query_scalar(&sql)
            .bind(request.source_type)
            .bind(request.source_post_id)
            .fetch_one(&self.pool)
            .await?)
    }

    async fn check_completed_import(&self, request: ImportCheck) -> Result<Option<bool>> {
        validate(&request)?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM image_asset WHERE sha256=? AND upload_expires_at IS NULL)",
        )
        .bind(&request.sha256)
        .fetch_one(&self.pool)
        .await?;
        if !exists {
            if request.post.position.is_none() {
                return Ok(None);
            }
            let mut conn = self.pool.acquire().await?;
            return Ok(purged_position(&mut conn, &request.post)
                .await?
                .then_some(false));
        }
        let compressed = request
            .post
            .raw_json
            .as_deref()
            .map(compress_json)
            .transpose()?;
        let mut tx = self.writer().await?;
        if purged_position(&mut tx, &request.post).await? {
            return Ok(Some(false));
        }
        let Some(id) = sqlx::query_scalar(
            "SELECT id FROM image_asset WHERE sha256=? AND upload_expires_at IS NULL",
        )
        .bind(&request.sha256)
        .fetch_optional(&mut *tx)
        .await?
        else {
            // Purged between the fast read and the write lock.
            return Ok(None);
        };
        let post = post_id(&mut tx, &request.post, compressed).await?;
        let promoted = promote(&mut tx, id, post).await?;
        link_media(&mut tx, post, id, request.post.position.as_ref()).await?;
        tx.commit().await?;
        Ok(Some(promoted))
    }

    async fn claim_upload(&self, request: UploadRequest) -> Result<UploadClaim> {
        let check = &request.check;
        validate(check)?;
        ensure!(
            request.width > 0
                && request.height > 0
                && request.file_size > 0
                && (request.content_type.starts_with("video/")
                    || request.content_type.starts_with("image/")),
            WorkerError::Invalid
        );
        let compressed = check
            .post
            .raw_json
            .as_deref()
            .map(compress_json)
            .transpose()?;
        let token = random_id()?;
        // The object path must never disclose the ownership token.
        let key = format!(
            "{}/{}/{}",
            check.post.source_type,
            check.sha256,
            random_id()?
        );
        let mut tx = self.writer().await?;
        if purged_position(&mut tx, &check.post).await? {
            return Ok(UploadClaim::Duplicate { promoted: false });
        }
        let existing = sqlx::query_as::<_, (i64, Option<bool>)>(
            "SELECT id, upload_expires_at > unixepoch() FROM image_asset WHERE sha256=?",
        )
        .bind(&check.sha256)
        .fetch_optional(&mut *tx)
        .await?;
        if matches!(existing, Some((_, Some(true)))) {
            return Ok(UploadClaim::Busy);
        }
        let post = post_id(&mut tx, &check.post, compressed).await?;
        if let Some((id, active)) = existing {
            let promoted = promote(&mut tx, id, post).await?;
            if active.is_none() {
                link_media(&mut tx, post, id, check.post.position.as_ref()).await?;
                tx.commit().await?;
                return Ok(UploadClaim::Duplicate { promoted });
            }
            abandon(&mut tx, id).await?;
        }
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO image_asset(post_id,sha256,s3_key_base,filename,width,height,file_size,content_type,source_url,upload_token,upload_expires_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,unixepoch()+?)
             ON CONFLICT(sha256) DO UPDATE SET
               post_id=COALESCE(image_asset.post_id,excluded.post_id),s3_key_base=excluded.s3_key_base,
               width=excluded.width,height=excluded.height,file_size=excluded.file_size,content_type=excluded.content_type,
               upload_token=excluded.upload_token,upload_expires_at=excluded.upload_expires_at,updated_at=datetime('now')
             RETURNING id")
            .bind(post)
            .bind(&check.sha256)
            .bind(&key)
            .bind(request.filename)
            .bind(request.width)
            .bind(request.height)
            .bind(request.file_size)
            .bind(request.content_type)
            .bind(request.source_url)
            .bind(&token)
            .bind(LEASE_SECONDS)
            .fetch_one(&mut *tx).await?;
        link_media(&mut tx, post, id, check.post.position.as_ref()).await?;
        if existing.is_none() {
            sqlx::query("INSERT INTO tag_job(image_id,status) VALUES(?,'uploading')")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(UploadClaim::Owned(Upload {
            lease: Lease { id, token },
            key,
            urls: None,
        }))
    }

    async fn complete_upload(&self, lease: Lease) -> Result<()> {
        let mut tx = self.writer().await?;
        if active_upload(&mut tx, &lease).await?.is_some() {
            let video: bool = sqlx::query_scalar(
                "UPDATE image_asset SET upload_expires_at=NULL,updated_at=datetime('now') WHERE id=?
                 RETURNING content_type LIKE 'video/%'")
                .bind(lease.id)
                .fetch_one(&mut *tx).await?;
            let sql = if video {
                "DELETE FROM tag_job WHERE image_id=? AND status='uploading'"
            } else {
                "UPDATE tag_job SET status='uploaded',updated_at=datetime('now') WHERE image_id=? AND status='uploading'"
            };
            ensure!(
                sqlx::query(sql)
                    .bind(lease.id)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
                    > 0,
                WorkerError::Conflict
            );
        }
        tx.commit().await?;
        Ok(())
    }

    async fn release_upload(&self, lease: Lease) -> Result<()> {
        let mut tx = self.writer().await?;
        ensure!(
            active_upload(&mut tx, &lease).await?.is_some(),
            WorkerError::Conflict
        );
        abandon(&mut tx, lease.id).await?;
        // Keep the hidden marker so lookup retries the post and old manual tags survive.
        sqlx::query("UPDATE image_asset SET upload_token=NULL,upload_expires_at=0,s3_key_base='' WHERE id=?")
            .bind(lease.id)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn renew_upload(&self, lease: Lease) -> Result<()> {
        let mut tx = self.writer().await?;
        ensure!(
            active_upload(&mut tx, &lease).await?.is_some(),
            WorkerError::Conflict
        );
        sqlx::query("UPDATE image_asset SET upload_expires_at=unixepoch()+? WHERE id=?")
            .bind(LEASE_SECONDS)
            .bind(lease.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

// A lost response may be retried by the final owner. The terminal status
// and token both have to match; never reapply predictions on a retry.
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
                sqlx::query(
                    "INSERT INTO image_tag(image_id,tag_id,source,score) VALUES(?,?,'wd14',?)
                     ON CONFLICT(image_id,tag_id) DO NOTHING",
                )
                .bind(image)
                .bind(tag)
                .bind(p.score)
                .execute(&mut *tx)
                .await?;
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

#[cfg(test)]
mod tests;
