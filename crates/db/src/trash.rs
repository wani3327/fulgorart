use super::Db;
use anyhow::Result;

// The confirmation covers all completed media in Trash, across pages and filters.
const TRASH_IDS: &str = "SELECT id FROM image_asset
    WHERE deleted_at IS NOT NULL AND upload_expires_at IS NULL ORDER BY id";

impl Db {
    pub async fn trash_ids(&self) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar(TRASH_IDS).fetch_all(&self.pool).await?)
    }

    /// Reject stale confirmations, including a restore and a new deletion
    /// that happen to leave the count unchanged.
    pub async fn empty_trash(&self, confirmed: &[i64]) -> Result<bool> {
        let mut tx = self.writer().await?;
        let current: Vec<i64> = sqlx::query_scalar(TRASH_IDS).fetch_all(&mut *tx).await?;
        if current != confirmed {
            return Ok(false);
        }

        sqlx::query(
            "INSERT OR IGNORE INTO purged_legacy_post(post_id)
             SELECT DISTINCT a.post_id FROM image_asset a
             WHERE a.deleted_at IS NOT NULL AND a.upload_expires_at IS NULL
               AND a.post_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM post_media m WHERE m.post_id=a.post_id)",
        )
        .execute(&mut *tx)
        .await?;

        // Match storage's optional legacy r2:// prefix. Only the last
        // reference to a shared key can unlink the files.
        sqlx::query(
            "WITH candidates AS (
                SELECT CASE WHEN substr(s3_key_base,1,5)='r2://' THEN substr(s3_key_base,6)
                            ELSE s3_key_base END AS base
                FROM image_asset WHERE deleted_at IS NOT NULL AND upload_expires_at IS NULL
             )
             INSERT OR IGNORE INTO pending_trash_delete(s3_key_base)
             SELECT base FROM candidates WHERE base != '' AND NOT EXISTS (
                 SELECT 1 FROM image_asset b WHERE b.s3_key_base IN (base, 'r2://'||base)
                   AND (b.deleted_at IS NULL OR b.upload_expires_at IS NOT NULL)
             )",
        )
        .execute(&mut *tx)
        .await?;

        // Foreign keys cascade tag jobs and image tags and clear post_media.image_id.
        sqlx::query(
            "DELETE FROM image_asset WHERE deleted_at IS NOT NULL AND upload_expires_at IS NULL",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn pending_trash_count(&self) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM pending_trash_delete")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub async fn pending_trash_deletes(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT s3_key_base FROM pending_trash_delete")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn finish_trash_delete(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM pending_trash_delete WHERE s3_key_base=?")
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
