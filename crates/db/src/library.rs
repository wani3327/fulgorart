use crate::{escape_like, Db, ImageGroupRow};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, QueryBuilder, Sqlite};

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GalleryFilter {
    pub source: String,
    pub artist: String,
    pub author: String,
    pub tag: String,
    pub from: String,
    pub until: String,
    pub rating: String,
    pub status: String,
    pub width: String,
    pub height: String,
    pub sort: String,
    pub seed: String,
    #[serde(skip)]
    pub include: Vec<String>,
    #[serde(skip)]
    pub exclude: Vec<String>,
    #[serde(skip)]
    pub trash: bool,
    #[serde(skip)]
    pub max_rating: Option<i64>,
}

#[derive(Serialize, FromRow)]
pub struct ImageMetadata {
    pub rating_rank: i64,
    pub deleted_at: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub source_type: Option<String>,
    pub source_post_url: Option<String>,
    pub uploaded_at: Option<String>,
    pub author_id: Option<i64>,
    pub artist: Option<String>,
    pub status: Option<String>,
}

#[derive(Serialize, FromRow)]
pub struct TagDetail {
    pub id: i64,
    pub name: String,
    pub category: Option<String>,
    pub score: Option<f64>,
    pub source: String,
}

#[derive(FromRow)]
pub struct ArtistSource {
    pub id: i64,
    pub name: String,
    pub source_type: String,
    pub source_author_id: String,
    pub url: Option<String>,
    pub fanbox_post: Option<String>,
}

#[derive(Serialize, FromRow)]
pub struct DirectoryEntry {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub image_count: i64,
}

// Use the most restrictive rating if an image has multiple labels.
// Unknown ratings (-1) are excluded when a content limit is set.
// Visit the handful of rating tags first and probe the image/tag unique index.
pub(crate) const RATING: &str = "COALESCE((
    SELECT MAX(CASE t.name WHEN 'explicit' THEN 3 WHEN 'questionable' THEN 2
               WHEN 'sensitive' THEN 1 WHEN 'general' THEN 0 END)
      FROM tag t CROSS JOIN image_tag it ON it.tag_id = t.id
     WHERE t.category = 'rating' AND it.image_id = a.id
), -1)";

// Several source positions can refer to one asset. Keep them for completion
// checks and display the asset once, at its last position in this post.
pub(crate) const POST_POSITION: &str = "(SELECT MAX(m.position) FROM post_media m
    WHERE m.post_id = a.post_id AND m.image_id = a.id)";

fn restrict_ratings(sql: &mut QueryBuilder<Sqlite>, max: Option<i64>) {
    if let Some(max) = max {
        sql.push(" AND rating_rank BETWEEN 0 AND ").push_bind(max);
    }
}

// Directory counts and autocomplete must use the same visible set. Materialize
// only for a rating limit so the check runs once per image, not once per tag.
fn visible_images(max: Option<i64>) -> QueryBuilder<'static, Sqlite> {
    let mut sql = QueryBuilder::new("WITH visible AS ");
    if let Some(limit) = max {
        sql.push("MATERIALIZED (SELECT a.id, a.post_id FROM image_asset a WHERE a.upload_expires_at IS NULL AND a.deleted_at IS NULL AND ")
            .push(RATING).push(" BETWEEN 0 AND ").push_bind(limit).push(") ");
    } else {
        sql.push("(SELECT id, post_id FROM image_asset WHERE upload_expires_at IS NULL AND deleted_at IS NULL) ");
    }
    sql
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct DirectoryQuery {
    pub q: String,
    pub category: String,
    pub sort: String,
    pub page: Option<i64>,
}

impl GalleryFilter {
    // Keep only small keys in the sort windows, loading full assets after paging.
    fn matches(&self, post: Option<i64>) -> QueryBuilder<'_, Sqlite> {
        let mut sql = QueryBuilder::new("WITH candidates AS (SELECT a.id, ");
        sql.push(if self.trash {
            "a.id"
        } else {
            "COALESCE(a.post_id, -a.id)"
        })
        .push(" AS grp, ")
        .push(RATING)
        .push(" AS rating_rank, ");
        sql.push(match self.sort.as_str() {
            "posted" => "julianday(p.uploaded_at)",
            "resolution" => "a.width * a.height",
            "oldest" => "a.created_at",
            _ if self.trash => "a.deleted_at",
            _ => "a.created_at",
        });
        sql.push(" AS sort_value, ").push(POST_POSITION);
        sql.push(
            " AS post_position FROM image_asset a
            LEFT JOIN post p ON p.id = a.post_id WHERE a.upload_expires_at IS NULL AND a.deleted_at IS ",
        );
        sql.push(if self.trash { "NOT NULL" } else { "NULL" });
        if let Some(id) = post {
            sql.push(" AND a.post_id = ").push_bind(id);
        }
        for tag in self
            .include
            .iter()
            .chain((!self.tag.is_empty()).then_some(&self.tag))
        {
            sql.push(" AND a.id IN (SELECT it.image_id FROM image_tag it JOIN tag t ON t.id = it.tag_id WHERE t.name = ")
               .push_bind(tag).push(")");
        }
        for tag in &self.exclude {
            sql.push(" AND a.id NOT IN (SELECT it.image_id FROM image_tag it JOIN tag t ON t.id = it.tag_id WHERE t.name = ")
               .push_bind(tag).push(")");
        }
        if !self.source.is_empty() {
            sql.push(" AND p.source_type = ").push_bind(&self.source);
        }
        if !self.author.is_empty() {
            sql.push(" AND p.author_id = ").push_bind(&self.author);
        }
        if !self.artist.is_empty() {
            let pattern = format!("%{}%", escape_like(&self.artist));
            sql.push(" AND p.author_id IN (SELECT id FROM author WHERE name LIKE ")
                .push_bind(pattern.clone())
                .push(" ESCAPE '\\' OR source_author_id LIKE ")
                .push_bind(pattern)
                .push(" ESCAPE '\\')");
        }
        if !self.status.is_empty() {
            sql.push(
                " AND COALESCE((SELECT status FROM tag_job WHERE image_id = a.id
                ORDER BY id DESC LIMIT 1), 'none') = ",
            )
            .push_bind(&self.status);
        }
        if !self.from.is_empty() {
            sql.push(" AND a.created_at >= ").push_bind(&self.from);
        }
        if !self.until.is_empty() {
            sql.push(" AND a.created_at < date(")
                .push_bind(&self.until)
                .push(", '+1 day')");
        }
        if let Ok(width) = self.width.parse::<i64>() {
            sql.push(" AND a.width >= ").push_bind(width);
        }
        if let Ok(height) = self.height.parse::<i64>() {
            sql.push(" AND a.height >= ").push_bind(height);
        }
        sql.push("), matches AS (SELECT * FROM candidates WHERE 1");
        restrict_ratings(&mut sql, self.max_rating);
        if !self.rating.is_empty() {
            let rank = match self.rating.as_str() {
                "general" => 0_i64,
                "sensitive" => 1,
                "questionable" => 2,
                "explicit" => 3,
                _ => -1,
            };
            sql.push(" AND rating_rank = ").push_bind(rank);
        }
        sql.push(")");
        sql
    }

    // Gallery pages and previous/next must agree on group order, including
    // ties and shuffle. Within each post we navigate in original image order.
    fn ordered(&self) -> QueryBuilder<'_, Sqlite> {
        let mut sql = self.matches(None);
        sql.push(
            ", grouped AS (
            SELECT *, COUNT(*) OVER g AS group_size, MAX(id) OVER g AS last_id,
                ROW_NUMBER() OVER (PARTITION BY grp
                    ORDER BY rating_rank DESC, post_position ASC NULLS LAST, id) AS cover, ",
        );
        match self.sort.as_str() {
            "oldest" => sql.push("MIN(sort_value) OVER g"),
            "random" => {
                // A per-search seed keeps the permutation stable across pages.
                let seed = self.seed.parse::<u32>().unwrap_or(1_327_217_885);
                sql.push("(((grp + 2147483647) * ")
                    .push_bind(i64::from(seed % 2147483646) + 1)
                    .push(") % 2147483647)")
            }
            _ => sql.push("MAX(sort_value) OVER g"),
        };
        sql.push(" AS ordering FROM matches WINDOW g AS (PARTITION BY grp))");
        sql
    }

    fn order(&self) -> &'static str {
        if self.sort == "oldest" {
            "ordering ASC, last_id ASC, post_position ASC NULLS LAST, id ASC"
        } else {
            "ordering DESC, last_id DESC, post_position ASC NULLS LAST, id ASC"
        }
    }
}

impl Db {
    pub async fn gallery_groups(
        &self,
        filter: &GalleryFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImageGroupRow>> {
        let mut sql = filter.ordered();
        sql.push(", page AS (SELECT * FROM grouped WHERE cover = 1 ORDER BY ")
           .push(filter.order()).push(" LIMIT ").push_bind(limit).push(" OFFSET ").push_bind(offset)
           .push(") SELECT a.*, page.group_size, page.rating_rank FROM page JOIN image_asset a USING(id) ORDER BY ")
           .push(filter.order());
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }

    pub async fn gallery_neighbors(
        &self,
        filter: &GalleryFilter,
        id: i64,
    ) -> Result<Option<(Option<i64>, Option<i64>)>> {
        let mut sql = filter.ordered();
        sql.push(
            ", neighbors AS (SELECT id, LAG(id) OVER w, LEAD(id) OVER w
            FROM grouped WINDOW w AS (ORDER BY ",
        )
        .push(filter.order())
        .push(")) SELECT * FROM neighbors WHERE id = ")
        .push_bind(id);
        let row: Option<(i64, Option<i64>, Option<i64>)> =
            sql.build_query_as().fetch_optional(&self.pool).await?;
        Ok(row.map(|(_, prev, next)| (prev, next)))
    }

    pub async fn gallery_post(
        &self,
        filter: &GalleryFilter,
        post: i64,
    ) -> Result<Vec<ImageGroupRow>> {
        let mut sql = filter.matches(Some(post));
        sql.push(" SELECT a.*, 1 AS group_size, m.rating_rank FROM matches m JOIN image_asset a USING(id)
                   ORDER BY m.post_position ASC NULLS LAST, a.id");
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }

    pub async fn image_metadata(
        &self,
        id: i64,
        trash: bool,
    ) -> Result<Option<(crate::ImageAssetRow, ImageMetadata)>> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            asset: crate::ImageAssetRow,
            #[sqlx(flatten)]
            metadata: ImageMetadata,
        }
        let row = sqlx::query_as::<_, Row>(&format!(
            "SELECT a.*, {RATING} AS rating_rank, p.title, p.caption, p.source_type, p.source_post_url, p.uploaded_at,
                    p.author_id, COALESCE(NULLIF(u.name,''), u.source_author_id) AS artist,
                    (SELECT status FROM tag_job WHERE image_id = a.id ORDER BY id DESC LIMIT 1) AS status
               FROM image_asset a LEFT JOIN post p ON p.id = a.post_id
               LEFT JOIN author u ON u.id = p.author_id
              WHERE a.id = ? AND a.upload_expires_at IS NULL AND (a.deleted_at IS NOT NULL) = ?"),
        ).bind(id).bind(trash).fetch_optional(&self.pool).await?;
        Ok(row.map(|row| (row.asset, row.metadata)))
    }

    pub async fn image_tag_details(&self, id: i64) -> Result<Vec<TagDetail>> {
        Ok(sqlx::query_as(
            "SELECT t.id, t.name, t.category, it.source, it.score
            FROM image_tag it JOIN tag t ON t.id = it.tag_id WHERE it.image_id = ?
            ORDER BY t.category, it.source, it.score DESC, t.name",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Separate per-model predictions for the image detail page.
    pub async fn image_model_predictions(&self, id: i64) -> Result<Vec<TagDetail>> {
        Ok(sqlx::query_as(
            "SELECT t.id,t.name,t.category,p.source,p.score
             FROM model_prediction p JOIN tag t ON t.id=p.tag_id
             WHERE p.image_id=? AND NOT EXISTS
               (SELECT 1 FROM rejected_tag r WHERE r.image_id=p.image_id AND r.tag_id=p.tag_id)
             ORDER BY t.category,t.name,p.source",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn set_trashed(&self, id: i64, trash: bool) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE image_asset SET deleted_at = CASE WHEN ? THEN datetime('now') END
            WHERE id = ? AND upload_expires_at IS NULL AND (deleted_at IS NULL) = ?",
        )
        .bind(trash)
        .bind(id)
        .bind(trash)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Fetch only the artists on this page. Older Fanbox imports keep the
    /// creator handle in the post URL, separate from the numeric user ID.
    pub async fn artist_sources(&self, ids: &[i64]) -> Result<Vec<ArtistSource>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut sql = QueryBuilder::new(
            "SELECT a.id, COALESCE(NULLIF(a.name, ''), a.source_author_id) AS name,
                    a.source_type, a.source_author_id, a.url,
                    CASE WHEN lower(a.source_type) = 'fanbox' THEN (
                        SELECT p.source_post_url FROM post p WHERE p.author_id = a.id
                          AND p.source_post_url LIKE 'https://www.fanbox.cc/@%/posts/%'
                        ORDER BY p.id DESC LIMIT 1
                    ) END AS fanbox_post
               FROM author a WHERE a.id IN (",
        );
        let mut values = sql.separated(", ");
        for &id in ids {
            values.push_bind(id);
        }
        sql.push(")");
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }

    pub async fn gallery_sources(&self) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT DISTINCT source_type FROM post ORDER BY source_type")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    pub async fn tag_categories(&self) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT COALESCE(category, 'uncategorized') FROM tag ORDER BY 1",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn add_manual_tag(&self, image: i64, tag: i64) -> Result<()> {
        let mut tx = self.writer().await?;
        // Adding an existing prediction must not erase its source and score.
        sqlx::query(
            "INSERT INTO image_tag (image_id,tag_id,source) VALUES (?,?,'manual')
                     ON CONFLICT(image_id,tag_id) DO NOTHING",
        )
        .bind(image)
        .bind(tag)
        .execute(&mut *tx)
        .await?;
        crate::recognition::confirm(&mut tx, image, tag).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn visible_tag_suggestions(
        &self,
        query: &str,
        limit: i64,
        max_rating: Option<i64>,
    ) -> Result<Vec<crate::TagSuggestion>> {
        let mut sql = visible_images(max_rating);
        let escaped = escape_like(query);
        sql.push(
            "SELECT t.name, t.category, COUNT(*) AS image_count
            FROM tag t JOIN image_tag it ON it.tag_id = t.id
            JOIN visible ON visible.id = it.image_id WHERE t.name LIKE ",
        )
        .push_bind(format!("%{escaped}%"))
        .push(" ESCAPE '\\' GROUP BY t.id ORDER BY (t.name LIKE ")
        .push_bind(format!("{escaped}%"))
        .push(" ESCAPE '\\') DESC, image_count DESC, t.name LIMIT ")
        .push_bind(limit);
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }

    pub async fn directory(
        &self,
        artists: bool,
        query: &DirectoryQuery,
        max_rating: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<DirectoryEntry>> {
        let mut sql = visible_images(max_rating);
        let (name, category) = if artists {
            (
                "COALESCE(NULLIF(d.name,''), d.source_author_id)",
                "d.source_type",
            )
        } else {
            ("d.name", "COALESCE(d.category, 'uncategorized')")
        };
        sql.push("SELECT d.id, ")
            .push(name)
            .push(" AS name, ")
            .push(category)
            .push(" AS category, COUNT(*) AS image_count FROM ");
        sql.push(if artists {
            "author d JOIN post p ON p.author_id = d.id JOIN visible ON visible.post_id = p.id"
        } else {
            "tag d JOIN image_tag it ON it.tag_id = d.id JOIN visible ON visible.id = it.image_id"
        });
        sql.push(" WHERE 1");
        if !query.q.is_empty() {
            sql.push(" AND ")
                .push(name)
                .push(" LIKE ")
                .push_bind(format!("%{}%", escape_like(&query.q)))
                .push(" ESCAPE '\\'");
        }
        if !query.category.is_empty() {
            sql.push(" AND ")
                .push(category)
                .push(" = ")
                .push_bind(query.category.clone());
        }
        sql.push(" GROUP BY d.id").push(if query.sort == "name" {
            " ORDER BY name COLLATE NOCASE, d.id"
        } else {
            " ORDER BY image_count DESC, name, d.id"
        });
        sql.push(" LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn library() -> Result<Db> {
        let db = Db::connect(std::path::Path::new(":memory:")).await?;
        sqlx::raw_sql(
            "INSERT INTO author (id, source_type, source_author_id, name) VALUES
                (1,'pixiv','42','Sky_100%'), (2,'x','artist2',NULL);
             INSERT INTO post (id,source_type,source_post_id,source_post_url,author_id,uploaded_at) VALUES
                (1,'pixiv','p','https://example.org/art',1,'2025-03-01'),
                (2,'x','q','https://example.org/q',2,'2025-01-01');
             INSERT INTO image_asset (id,post_id,sha256,s3_key_base,width,height,created_at) VALUES
                (1,1,'a','a',900,900,'2025-03-01 08:00:00'),
                (2,1,'b','b',800,900,'2025-03-01 23:59:59'),
                (3,2,'c','c',1800,1400,'2025-03-03 10:00:00'),
                (4,NULL,'d','d',NULL,NULL,'2025-03-02 00:00:00');
             INSERT INTO tag (id,name,category) VALUES
                (1,'general','rating'), (2,'sensitive','rating'), (3,'city_lights','general');
             INSERT INTO image_tag (image_id,tag_id,source,score) VALUES
                (1,1,'wd14',0.9), (2,2,'wd14',0.8), (2,3,'manual',NULL), (3,1,'wd14',0.9);
             INSERT INTO tag_job (image_id,status) VALUES
                (1,'tagged'), (2,'failed'), (2,'uploaded'), (3,'tagged');",
        ).execute(&db.pool).await?;
        Ok(db)
    }

    #[tokio::test]
    async fn filtering_precedes_folding_and_uses_latest_job() -> Result<()> {
        let db = library().await?;
        let mut f = GalleryFilter {
            artist: "_100%".into(),
            source: "pixiv".into(),
            author: "1".into(),
            from: "2025-03-01".into(),
            until: "2025-03-01".into(),
            width: "800".into(),
            height: "900".into(),
            status: "uploaded".into(),
            rating: "sensitive".into(),
            tag: "city_lights".into(),
            ..Default::default()
        };
        let rows = db.gallery_groups(&f, 10, 0).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].asset.id, rows[0].group_size), (2, 1));
        assert_eq!(db.gallery_post(&f, 1).await?.len(), 1);
        assert_eq!(db.gallery_neighbors(&f, 2).await?, Some((None, None)));
        f.status = "failed".into();
        assert!(db.gallery_groups(&f, 10, 0).await?.is_empty());
        f.status.clear();
        f.width = "801".into();
        assert!(db.gallery_post(&f, 1).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn neighbors_and_pages_agree_for_every_sort() -> Result<()> {
        let db = library().await?;
        for sort in ["", "oldest", "resolution", "posted", "random"] {
            let f = GalleryFilter {
                sort: sort.into(),
                seed: "1493158211".into(),
                ..Default::default()
            };
            let mut groups = db.gallery_groups(&f, 1, 0).await?;
            groups.extend(db.gallery_groups(&f, 2, 1).await?);
            let mut order = vec![];
            for group in groups {
                if group.group_size == 2 {
                    order.extend([1, 2]);
                } else {
                    order.push(group.asset.id);
                }
            }
            assert_eq!(order.len(), 4);
            match sort {
                "" => assert_eq!(order, [3, 4, 1, 2]),
                "oldest" => assert_eq!(order, [1, 2, 4, 3]),
                "resolution" => assert_eq!(order, [3, 1, 2, 4]),
                "posted" => assert_eq!(order, [1, 2, 3, 4]),
                _ => {}
            }
            for (i, id) in order.iter().enumerate() {
                let prev = i.checked_sub(1).map(|i| order[i]);
                let next = order.get(i + 1).copied();
                assert_eq!(db.gallery_neighbors(&f, *id).await?, Some((prev, next)));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn rating_limit_hides_unrated_and_restricts_counts_and_navigation() -> Result<()> {
        let db = library().await?;
        let f = GalleryFilter {
            max_rating: Some(0),
            ..Default::default()
        };
        let rows = db.gallery_groups(&f, 10, 0).await?;
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].asset.id, rows[1].group_size), (1, 1));
        assert_eq!(db.gallery_post(&f, 1).await?.len(), 1);
        assert_eq!(db.gallery_neighbors(&f, 3).await?, Some((None, Some(1))));
        assert!(db
            .visible_tag_suggestions("city", 5, Some(0))
            .await?
            .is_empty());
        let tags = db
            .directory(false, &DirectoryQuery::default(), Some(0), 20, 0)
            .await?;
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].image_count, 2);
        let query = DirectoryQuery {
            q: "artist2".into(),
            category: "x".into(),
            ..Default::default()
        };
        assert_eq!(db.directory(true, &query, Some(0), 10, 0).await?[0].id, 2);
        Ok(())
    }

    #[tokio::test]
    async fn trash_hides_assets_and_pauses_jobs_without_losing_metadata() -> Result<()> {
        let db = library().await?;
        db.add_manual_tag(2, 2).await?;
        assert!(db.set_trashed(2, true).await?);
        assert!(!db.set_trashed(2, true).await?);
        assert!(db.get_image_asset_by_id(2).await?.is_none());
        assert!(db
            .list_image_assets_by_tags(&["city_lights".into()], &[], 1, 10)
            .await?
            .is_empty());
        assert!(db.suggest_tags("city", 5).await?.is_empty());
        assert!(db.get_pending_tag_jobs_with_keys(1).await?.is_empty());
        assert_eq!(
            db.dashboard_sources()
                .await?
                .iter()
                .map(|s| s.images)
                .sum::<i64>(),
            3
        );
        let trash = GalleryFilter {
            trash: true,
            ..Default::default()
        };
        assert_eq!(db.gallery_groups(&trash, 10, 0).await?[0].asset.id, 2);
        let (_, meta) = db.image_metadata(2, true).await?.unwrap();
        assert!(meta.deleted_at.is_some());
        assert_eq!(meta.artist.as_deref(), Some("Sky_100%"));
        assert!(db.set_trashed(2, false).await?);
        assert!(db.image_metadata(2, true).await?.is_none());
        assert_eq!(db.get_pending_tag_jobs(1).await?[0].image_id, 2);
        let tags = db.image_tag_details(2).await?;
        assert_eq!(tags.len(), 2);
        assert!(tags
            .iter()
            .any(|t| t.source == "wd14" && t.score == Some(0.8)));
        assert!(tags
            .iter()
            .any(|t| t.source == "manual" && t.score.is_none()));
        Ok(())
    }
}

impl Db {
    pub async fn edit_local_metadata(&self, id: i64, title: &str, caption: &str) -> Result<()> {
        let n=sqlx::query("UPDATE post SET title=?,caption=? WHERE source_type='local' AND id=(SELECT post_id FROM image_asset WHERE id=? AND deleted_at IS NULL AND upload_expires_at IS NULL)")
            .bind(title).bind(caption).bind(id).execute(&self.pool).await?;
        anyhow::ensure!(n.rows_affected() == 1, "Only local posts can be edited");
        Ok(())
    }

    pub async fn retry_failed_tag(&self, id: i64) -> Result<()> {
        let n=sqlx::query("UPDATE tag_job SET status='uploaded',error=NULL,updated_at=datetime('now') WHERE status='failed' AND id=(SELECT MAX(id) FROM tag_job WHERE image_id=?) AND EXISTS(SELECT 1 FROM image_asset WHERE id=? AND deleted_at IS NULL AND content_type NOT LIKE 'video/%')")
            .bind(id).bind(id).execute(&self.pool).await?;
        anyhow::ensure!(n.rows_affected() == 1, "No failed tag job");
        Ok(())
    }
}
