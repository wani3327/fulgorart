use crate::Db;

#[derive(Debug, sqlx::FromRow, serde::Serialize)]
pub struct SourceStats {
    pub source: Option<String>,
    pub last_ingest: Option<String>,
    pub posts: i64,
    pub images: i64,
    pub uploading: i64,
    pub queued: i64,
    pub running: i64,
    pub tagged: i64,
    pub failed: i64,
    pub untracked: i64,
}

impl Db {
    /// Count assets once, even after re-queuing. An uploading asset is only
    /// a claim and can still be deleted if object storage rejects the upload.
    pub async fn dashboard_sources(&self) -> anyhow::Result<Vec<SourceStats>> {
        Ok(sqlx::query_as(
            "SELECT CASE lower(p.source_type)
                        WHEN 'twitter' THEN 'x'
                        ELSE lower(p.source_type)
                    END AS source,
                    MAX(a.created_at) FILTER (WHERE j.status IS NOT 'uploading') AS last_ingest,
                    COUNT(DISTINCT a.post_id) FILTER (WHERE j.status IS NOT 'uploading') AS posts,
                    COUNT(*) FILTER (WHERE j.status IS NOT 'uploading') AS images,
                    COUNT(*) FILTER (WHERE j.status = 'uploading') AS uploading,
                    COUNT(*) FILTER (WHERE j.status = 'uploaded') AS queued,
                    COUNT(*) FILTER (WHERE j.status = 'running') AS running,
                    COUNT(*) FILTER (WHERE j.status = 'tagged') AS tagged,
                    COUNT(*) FILTER (WHERE j.status = 'failed') AS failed,
                    COUNT(*) FILTER (WHERE j.id IS NULL) AS untracked
               FROM image_asset a
               LEFT JOIN post p ON p.id = a.post_id
               LEFT JOIN tag_job j ON j.id = (
                    SELECT MAX(id) FROM tag_job WHERE image_id = a.id
               )
              WHERE a.deleted_at IS NULL
              GROUP BY source
              ORDER BY last_ingest DESC, source",
        )
        .fetch_all(&self.pool)
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn groups_by_site_using_only_the_latest_job_per_asset() {
        let db = Db::connect(std::path::Path::new(":memory:")).await.unwrap();
        assert!(db.dashboard_sources().await.unwrap().is_empty());
        sqlx::raw_sql(
            "INSERT INTO post (id, source_type, source_post_id, source_post_url) VALUES
                (1, 'pixiv', 'a', ''), (2, 'x', 'b', ''), (3, 'twitter', 'c', '');
             INSERT INTO image_asset (id, post_id, sha256, s3_key_base, created_at) VALUES
                (1, 1, 'a', 'a', '2026-01-01 00:00:00'),
                (2, 1, 'b', 'b', '2026-01-02 00:00:00'),
                (3, 1, 'c', 'c', '2026-01-05 00:00:00'),
                (4, 2, 'd', 'd', '2026-01-03 00:00:00'),
                (5, 3, 'e', 'e', '2026-01-03 00:00:00'),
                (6, NULL, 'f', 'f', '2026-01-01 00:00:00');
             INSERT INTO tag_job (image_id, status) VALUES
                (1, 'failed'), (1, 'tagged'), (2, 'uploaded'), (3, 'uploading'),
                (4, 'running'), (5, 'failed');",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        let rows = db.dashboard_sources().await.unwrap();
        assert_eq!(rows.len(), 3);
        let x = &rows[0];
        assert_eq!(x.source.as_deref(), Some("x"));
        assert_eq!((x.images, x.posts, x.running, x.failed), (2, 2, 1, 1));
        let pixiv = &rows[1];
        assert_eq!(pixiv.last_ingest.as_deref(), Some("2026-01-02 00:00:00"));
        assert_eq!((pixiv.images, pixiv.posts, pixiv.uploading), (2, 1, 1));
        assert_eq!((pixiv.tagged, pixiv.queued, pixiv.failed), (1, 1, 0));
        assert_eq!(rows[2].source, None);
        assert_eq!((rows[2].images, rows[2].untracked), (1, 1));
    }
}
