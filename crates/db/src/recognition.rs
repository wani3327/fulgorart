//! The web server stores labels, decisions and reference IDs. Model inference
//! and the feature index belong to the desktop worker.
use crate::{Db, ImageGroupRow, StoredJson};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

#[derive(sqlx::FromRow, Serialize)]
pub struct WorkerImage {
    pub id: i64,
    pub sha256: String,
    pub reference: Option<String>,
    #[sqlx(try_from = "StoredJson")]
    #[serde(skip)]
    raw_json: Option<String>,
    #[sqlx(skip)]
    pub pixiv_tags: Vec<String>,
}

// gallery-dl usually returns strings. Also handle Pixiv's structured tags.
fn pixiv_tags(raw: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return vec![];
    };
    let tags = &value["tags"];
    tags.as_array()
        .or_else(|| tags["tags"].as_array())
        .into_iter()
        .flatten()
        .flat_map(|tag| {
            [
                tag.as_str(),
                tag["name"].as_str(),
                tag["tag"].as_str(),
                tag["translated_name"].as_str(),
                tag["translation"]["en"].as_str(),
            ]
        })
        .flatten()
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .take(128)
        .map(str::to_owned)
        .collect()
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Suggestion {
    pub tag_id: i64,
    pub category: Option<String>,
    pub name: String,
    pub source: String,
    pub version: String,
    pub score: Option<f64>,
}

#[derive(Deserialize)]
pub struct Prediction {
    pub name: String,
    pub category: String,
    pub score: Option<f64>,
}

#[derive(Deserialize)]
pub struct Results {
    pub sha256: String,
    pub source: String,
    pub version: String,
    pub predictions: Vec<Prediction>,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl Results {
    pub fn valid(&self) -> bool {
        matches!(self.source.as_str(), "pixiv" | "ccip" | "pixai")
            && !self.version.is_empty()
            && self.version.len() <= 96
            && self.predictions.len() <= 128
            && self.predictions.iter().all(|p| {
                valid_name(&p.name)
                    && matches!(
                        p.category.as_str(),
                        "character" | "copyright" | "general" | "style" | "meta"
                    )
                    && (self.source != "ccip" || p.category == "character")
                    && match (self.source.as_str(), p.score) {
                        ("pixiv", None) => true,
                        ("ccip" | "pixai", Some(s)) => (0.0..=1.0).contains(&s),
                        _ => false,
                    }
            })
    }
}

async fn manual(conn: &mut SqliteConnection, image: i64, tag: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO image_tag(image_id, tag_id, source) VALUES (?, ?, 'manual')
                 ON CONFLICT(image_id, tag_id) DO UPDATE SET source='manual', score=NULL",
    )
    .bind(image)
    .bind(tag)
    .execute(&mut *conn)
    .await?;
    confirm(conn, image, tag).await
}

pub(crate) async fn confirm(conn: &mut SqliteConnection, image: i64, tag: i64) -> Result<()> {
    sqlx::query("DELETE FROM rejected_tag WHERE image_id=? AND tag_id=?")
        .bind(image)
        .bind(tag)
        .execute(&mut *conn)
        .await?;
    clear_suggestions(conn, image, tag).await
}

async fn clear_suggestions(conn: &mut SqliteConnection, image: i64, tag: i64) -> Result<()> {
    sqlx::query("DELETE FROM tag_suggestion WHERE image_id=? AND tag_id=?")
        .bind(image)
        .bind(tag)
        .execute(conn)
        .await?;
    Ok(())
}

pub(crate) async fn automatic(
    conn: &mut SqliteConnection,
    image: i64,
    tag: i64,
    source: &str,
    score: Option<f64>,
) -> Result<()> {
    if matches!(source, "wd14" | "pixai") {
        sqlx::query(
            "INSERT INTO model_prediction(image_id,tag_id,source,score) VALUES (?,?,?,?)
                     ON CONFLICT(image_id,tag_id,source) DO UPDATE SET score=excluded.score",
        )
        .bind(image)
        .bind(tag)
        .bind(source)
        .bind(score)
        .execute(&mut *conn)
        .await?;
    }
    let result = sqlx::query(
        "INSERT INTO image_tag(image_id, tag_id, source, score)
         SELECT ?1, ?2, ?3, ?4 WHERE NOT EXISTS
           (SELECT 1 FROM rejected_tag WHERE image_id=?1 AND tag_id=?2)
         ON CONFLICT(image_id, tag_id) DO UPDATE SET source=excluded.source, score=excluded.score
         WHERE image_tag.source=excluded.source
            OR (image_tag.source='pixai' AND excluded.source='wd14')",
    )
    .bind(image)
    .bind(tag)
    .bind(source)
    .bind(score)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() > 0 {
        clear_suggestions(conn, image, tag).await?;
    }
    Ok(())
}

// Refresh one model without losing overlapping predictions from the other.
pub(crate) async fn clear_model(
    conn: &mut SqliteConnection,
    image: i64,
    source: &str,
) -> Result<()> {
    sqlx::query("DELETE FROM model_prediction WHERE image_id=? AND source=?")
        .bind(image)
        .bind(source)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM image_tag WHERE image_id=? AND source=?")
        .bind(image)
        .bind(source)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT OR IGNORE INTO image_tag(image_id,tag_id,source,score)
         SELECT p.image_id,p.tag_id,p.source,p.score FROM model_prediction p
         WHERE p.image_id=? AND NOT EXISTS
         (SELECT 1 FROM rejected_tag r WHERE r.image_id=p.image_id AND r.tag_id=p.tag_id)
         ORDER BY p.source DESC",
    )
    .bind(image)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

impl Db {
    pub async fn insert_image_tag(
        &self,
        image: i64,
        tag: i64,
        source: &str,
        score: Option<f64>,
    ) -> Result<()> {
        let mut tx = self.writer().await?;
        if source == "manual" {
            manual(&mut tx, image, tag).await?;
        } else {
            automatic(&mut tx, image, tag, source, score).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_image_tag(&self, image: i64, tag: i64) -> Result<()> {
        let mut tx = self.writer().await?;
        sqlx::query("INSERT OR IGNORE INTO rejected_tag(image_id,tag_id) VALUES (?,?)")
            .bind(image)
            .bind(tag)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM image_tag WHERE image_id=? AND tag_id=?")
            .bind(image)
            .bind(tag)
            .execute(&mut *tx)
            .await?;
        clear_suggestions(&mut tx, image, tag).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_reference(&self, image: i64, name: Option<&str>) -> Result<()> {
        let mut tx = self.writer().await?;
        sqlx::query("DELETE FROM character_reference WHERE image_id=?")
            .bind(image)
            .execute(&mut *tx)
            .await?;
        if let Some(name) = name {
            ensure!(valid_name(name), "invalid character name");
            let tag: i64 = sqlx::query_scalar(
                "INSERT INTO tag(name,category) VALUES (?, 'character')
                 ON CONFLICT(name) DO UPDATE SET category='character'
                 WHERE tag.category IS NULL OR tag.category='character' RETURNING id",
            )
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            manual(&mut tx, image, tag).await?;
            sqlx::query("INSERT INTO character_reference(image_id,tag_id) VALUES (?,?)")
                .bind(image)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn reference(&self, image: i64) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT t.name FROM character_reference r JOIN tag t ON t.id=r.tag_id WHERE r.image_id=?")
            .bind(image).fetch_optional(&self.pool).await?)
    }

    pub async fn worker_page(
        &self,
        after: i64,
        references: bool,
        metadata: bool,
    ) -> Result<Vec<WorkerImage>> {
        let join = if references { "JOIN" } else { "LEFT JOIN" };
        let mut rows = sqlx::query_as::<_,WorkerImage>(&format!(
            "SELECT i.id, i.sha256, t.name AS reference,
                    CASE WHEN ? AND p.source_type='pixiv' THEN p.raw_json END AS raw_json
             FROM image_asset i {join} character_reference r ON r.image_id=i.id
             LEFT JOIN tag t ON t.id=r.tag_id LEFT JOIN post p ON p.id=i.post_id
             WHERE i.id>? AND i.deleted_at IS NULL AND i.upload_expires_at IS NULL AND i.content_type LIKE 'image/%'
             ORDER BY i.id LIMIT 100"))
            .bind(metadata).bind(after).fetch_all(&self.pool).await?;
        for row in &mut rows {
            if let Some(raw) = row.raw_json.take() {
                row.pixiv_tags = pixiv_tags(&raw);
            }
        }
        Ok(rows)
    }

    // Refresh one source atomically, including an empty result after a reference change.
    pub async fn save_results(&self, image: i64, batch: &Results) -> Result<()> {
        ensure!(batch.valid(), "invalid predictions");
        let mut tx = self.writer().await?;
        sqlx::query("DELETE FROM tag_suggestion WHERE image_id=? AND source=?")
            .bind(image)
            .bind(&batch.source)
            .execute(&mut *tx)
            .await?;
        let sha: String = sqlx::query_scalar("SELECT sha256 FROM image_asset WHERE id=?")
            .bind(image)
            .fetch_one(&mut *tx)
            .await?;
        ensure!(sha == batch.sha256, "image changed");
        if batch.source == "pixai" {
            clear_model(&mut tx, image, "pixai").await?;
        }
        for pred in &batch.predictions {
            let tag: i64 = sqlx::query_scalar(
                "INSERT INTO tag(name,category) VALUES (?,?)
                 ON CONFLICT(name) DO UPDATE SET category=coalesce(tag.category,excluded.category)
                 RETURNING id",
            )
            .bind(&pred.name)
            .bind(&pred.category)
            .fetch_one(&mut *tx)
            .await?;
            if batch.source == "pixai" && pred.category != "character" {
                automatic(&mut tx, image, tag, "pixai", pred.score).await?;
            } else {
                sqlx::query(
                    "INSERT OR IGNORE INTO tag_suggestion(image_id,tag_id,source,version,score)
                     SELECT ?1,?2,?3,?4,?5
                     WHERE NOT EXISTS (SELECT 1 FROM rejected_tag WHERE image_id=?1 AND tag_id=?2)
                       AND NOT EXISTS (SELECT 1 FROM image_tag WHERE image_id=?1 AND tag_id=?2)",
                )
                .bind(image)
                .bind(tag)
                .bind(&batch.source)
                .bind(&batch.version)
                .bind(pred.score)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn suggestions(&self, image: i64) -> Result<Vec<Suggestion>> {
        Ok(sqlx::query_as(
            "SELECT s.*, t.name, t.category FROM tag_suggestion s JOIN tag t ON t.id=s.tag_id
                           WHERE s.image_id=? ORDER BY t.name,s.source",
        )
        .bind(image)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn review_page(
        &self,
        after: i64,
        references: bool,
        max_rating: Option<i64>,
    ) -> Result<Vec<ImageGroupRow>> {
        let table = if references {
            "character_reference"
        } else {
            "tag_suggestion"
        };
        Ok(sqlx::query_as(&format!(
            "SELECT a.*, 1 AS group_size, {} AS rating_rank
             FROM (SELECT DISTINCT image_id FROM {table} WHERE image_id>?1) q
             JOIN image_asset a ON a.id=q.image_id
             WHERE a.deleted_at IS NULL AND a.content_type LIKE 'image/%'
               AND (?2 IS NULL OR rating_rank BETWEEN 0 AND ?2)
             ORDER BY a.id LIMIT 25",
            crate::library::RATING
        ))
        .bind(after)
        .bind(max_rating)
        .fetch_all(&self.pool)
        .await?)
    }

    // Never let a stale browser tab reject a tag somebody has already accepted.
    pub async fn decide(&self, image: i64, tag: i64, accept: bool) -> Result<bool> {
        let mut tx = self.writer().await?;
        let removed = sqlx::query("DELETE FROM tag_suggestion WHERE image_id=? AND tag_id=?")
            .bind(image)
            .bind(tag)
            .execute(&mut *tx)
            .await?;
        if removed.rows_affected() == 0 {
            return Ok(false);
        }
        if accept {
            manual(&mut tx, image, tag).await?;
        } else {
            sqlx::query("INSERT OR IGNORE INTO rejected_tag(image_id,tag_id) VALUES (?,?)")
                .bind(image)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GalleryImportPostArgs;

    async fn fixture() -> (Db, i64) {
        let db = Db::connect(std::path::Path::new(":memory:")).await.unwrap();
        let raw = serde_json::json!({"tags":["猫", {"name":"ミカ","translated_name":"Mika"}],
                                      "caption":"not needed".repeat(200)})
        .to_string();
        let post = db
            .insert_post(
                &GalleryImportPostArgs {
                    source_type: "pixiv",
                    source_post_id: "123",
                    source_post_url: "https://example.org",
                    uploaded_at: None,
                    title: None,
                    caption: None,
                    raw_json: Some(&raw),
                },
                None,
            )
            .await
            .unwrap();
        let id=sqlx::query("INSERT INTO image_asset(post_id,sha256,s3_key_base,content_type,upload_expires_at) VALUES(?,'abc','key','image/png',1)").bind(post.id).execute(&db.pool).await.unwrap().last_insert_rowid();
        assert!(db.worker_page(0, false, true).await.unwrap().is_empty());
        sqlx::query("UPDATE image_asset SET upload_expires_at=NULL")
            .execute(&db.pool)
            .await
            .unwrap();
        (db, id)
    }

    fn results(source: &str) -> Results {
        Results {
            sha256: "abc".into(),
            source: source.into(),
            version: "v1".into(),
            predictions: vec![Prediction {
                name: "mika".into(),
                category: "character".into(),
                score: (source != "pixiv").then_some(0.98),
            }],
        }
    }

    #[tokio::test]
    async fn metadata_and_references_are_bounded_and_opt_in() {
        let (db, id) = fixture().await;
        let page = db.worker_page(0, false, true).await.unwrap();
        assert_eq!(page[0].pixiv_tags, ["猫", "ミカ", "Mika"]);
        assert!(db.worker_page(0, false, false).await.unwrap()[0]
            .pixiv_tags
            .is_empty());
        assert!(db.worker_page(id, false, true).await.unwrap().is_empty());
        assert!(db.worker_page(0, true, false).await.unwrap().is_empty());
        db.set_reference(id, Some("mika")).await.unwrap();
        assert_eq!(
            db.worker_page(0, true, false).await.unwrap()[0]
                .reference
                .as_deref(),
            Some("mika")
        );
        db.set_reference(id, None).await.unwrap();
        assert_eq!(db.get_image_tags(id).await.unwrap()[0].name, "mika");
        db.set_reference(id, Some("mika")).await.unwrap();
        let tag = db.get_image_tags(id).await.unwrap()[0].id;
        db.delete_image_tag(id, tag).await.unwrap();
        assert!(db.reference(id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn review_preserves_manual_decisions_across_models_and_replays() {
        let (db, id) = fixture().await;
        for source in ["pixai", "ccip", "pixiv", "ccip"] {
            db.save_results(id, &results(source)).await.unwrap();
        }
        let suggestions = db.suggestions(id).await.unwrap();
        assert_eq!(suggestions.len(), 3);
        assert!(db.get_image_tags(id).await.unwrap().is_empty());
        assert_eq!(db.review_page(0, false, None).await.unwrap().len(), 1);
        let tag = suggestions[0].tag_id;
        assert!(db.decide(id, tag, false).await.unwrap());
        db.save_results(id, &results("ccip")).await.unwrap();
        db.insert_image_tag(id, tag, "wd14", Some(0.99))
            .await
            .unwrap();
        assert!(db.get_image_tags(id).await.unwrap().is_empty());
        assert!(db.suggestions(id).await.unwrap().is_empty());
        db.set_reference(id, Some("mika")).await.unwrap();
        db.insert_image_tag(id, tag, "wd14", Some(0.99))
            .await
            .unwrap();
        let source: String = sqlx::query_scalar("SELECT source FROM image_tag")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(source, "manual");
    }

    #[tokio::test]
    async fn removing_a_pixai_prediction_preserves_overlapping_wd_tags() {
        let (db, id) = fixture().await;
        let mut batch = results("pixai");
        batch.predictions[0].category = "general".into();
        db.save_results(id, &batch).await.unwrap();
        let tag = db.get_image_tags(id).await.unwrap()[0].id;
        db.insert_image_tag(id, tag, "wd14", Some(0.95))
            .await
            .unwrap();
        batch.predictions.clear();
        db.save_results(id, &batch).await.unwrap();
        assert_eq!(db.get_image_tags(id).await.unwrap()[0].id, tag);
    }

    #[tokio::test]
    async fn stores_both_models_and_restores_overlap_on_refresh() {
        let (db, id) = fixture().await;
        let tag = db
            .get_or_create_tag("blue_hair", Some("general"))
            .await
            .unwrap();
        db.insert_image_tag(id, tag.id, "wd14", Some(0.8))
            .await
            .unwrap();
        db.insert_image_tag(id, tag.id, "pixai", Some(0.9))
            .await
            .unwrap();
        let predictions = db.image_model_predictions(id).await.unwrap();
        assert_eq!(predictions.len(), 2);
        assert_eq!(
            predictions
                .iter()
                .find(|p| p.source == "pixai")
                .unwrap()
                .score,
            Some(0.9)
        );
        let mut tx = db.writer().await.unwrap();
        clear_model(&mut tx, id, "wd14").await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(db.image_model_predictions(id).await.unwrap().len(), 1);
        assert_eq!(db.get_image_tags(id).await.unwrap()[0].name, "blue_hair");
        db.delete_image_tag(id, tag.id).await.unwrap();
        assert!(db.image_model_predictions(id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_is_atomic_and_does_not_override_accepted_tags() {
        let (db, id) = fixture().await;
        let mut batch = results("pixai");
        batch.predictions.push(Prediction {
            name: "solo".into(),
            category: "general".into(),
            score: Some(0.9),
        });
        db.save_results(id, &batch).await.unwrap();
        let solo = db.get_image_tags(id).await.unwrap()[0].id;
        batch.sha256 = "stale".into();
        assert!(db.save_results(id, &batch).await.is_err());
        let tag = db.suggestions(id).await.unwrap()[0].tag_id;
        assert!(db.decide(id, tag, true).await.unwrap());
        assert!(!db.decide(id, tag, false).await.unwrap());
        db.delete_image_tag(id, solo).await.unwrap();
        batch.sha256 = "abc".into();
        db.save_results(id, &batch).await.unwrap();
        assert!(db.suggestions(id).await.unwrap().is_empty());
        let tags = db.get_image_tags(id).await.unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "mika");
    }
}
