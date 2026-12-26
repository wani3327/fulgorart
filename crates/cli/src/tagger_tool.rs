use std::collections::HashMap;

use anyhow::{Context, Result};
use clap::Args as ClapArgs;
use fulgorart_db::{Db, TagJobWithKey};
use fulgorart_storage::R2Client;
use fulgorart_tagger::{TagPrediction, Wd14Tagger};

#[derive(Debug, Clone, ClapArgs)]
pub struct Args {
    /// Number of pending jobs to process per fetch
    #[arg(long, default_value_t = fulgorart_core::config::get().tagger.local_batch_size.map_or(20, |v| i64::from(v.get())))]
    pub batch_size: i64,
}

#[derive(Debug, Clone)]
struct Wd14Label {
    name: String,
    category: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Wd14LabelIndex {
    by_tag_id: HashMap<i64, Wd14Label>,
}

#[derive(Debug, serde::Deserialize)]
struct Wd14CsvRow {
    tag_id: i64,
    name: String,
    category: i32,
}

impl Wd14LabelIndex {
    pub(crate) fn load(labels_path: &str) -> Result<Self> {
        let mut reader = csv::Reader::from_path(labels_path)
            .with_context(|| format!("Cannot open WD14 labels CSV '{labels_path}'"))?;
        let mut by_tag_id = HashMap::new();

        for row in reader.deserialize::<Wd14CsvRow>() {
            let row = row.context("Failed to parse WD14 labels row")?;
            by_tag_id.insert(
                row.tag_id,
                Wd14Label {
                    name: row.name,
                    category: wd14_category_name(row.category).to_string(),
                },
            );
        }

        Ok(Self { by_tag_id })
    }

    fn get(&self, tag_id: i64) -> Option<&Wd14Label> {
        self.by_tag_id.get(&tag_id)
    }
}

fn wd14_category_name(category_id: i32) -> &'static str {
    match category_id {
        0 => "general",
        1 => "artist",
        4 => "character",
        5 => "meta",
        9 => "rating",
        _ => "general",
    }
}

/// `image_tag.source` recorded for WD14 predictions, local or remote.
pub(crate) const WD14_TAG_SOURCE: &str = "wd14";

/// Store WD14 predictions for an image, mapping WD14 label ids to DB tags.
pub(crate) async fn save_predictions(
    db: &Db,
    labels: &Wd14LabelIndex,
    image_id: i64,
    predictions: Vec<TagPrediction>,
) -> Result<()> {
    for prediction in keep_top_rating(predictions) {
        let label = labels
            .get(prediction.tag_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown WD14 tag id {}", prediction.tag_id))?;
        let tag_row = db
            .get_or_create_tag(&label.name, Some(&label.category))
            .await?;
        db.insert_image_tag(
            image_id,
            tag_row.id,
            WD14_TAG_SOURCE,
            Some(prediction.score as f64),
        )
        .await?;
    }

    Ok(())
}

/// WD14 category id for the rating labels (general/sensitive/questionable/explicit).
const WD14_RATING_CATEGORY: i32 = 9;

/// The tagger scores every rating label; an image has exactly one rating, so
/// keep only the highest-scoring one and drop the rest.
fn keep_top_rating(predictions: Vec<TagPrediction>) -> Vec<TagPrediction> {
    let top_rating = predictions
        .iter()
        .filter(|p| p.category_id == WD14_RATING_CATEGORY)
        .max_by(|a, b| a.score.total_cmp(&b.score))
        .map(|p| p.tag_id);
    predictions
        .into_iter()
        .filter(|p| p.category_id != WD14_RATING_CATEGORY || Some(p.tag_id) == top_rating)
        .collect()
}

async fn apply_job_tags(
    db: &Db,
    labels: &Wd14LabelIndex,
    tagger: &Wd14Tagger,
    job: &TagJobWithKey,
    bytes: &[u8],
) -> Result<()> {
    let predictions = tagger.tag(bytes)?;
    save_predictions(db, labels, job.image_id, predictions).await
}

pub async fn run(args: Args, db: &Db, r2: &R2Client) -> Result<()> {
    let batch_size = args.batch_size.max(1);
    let settings = fulgorart_tagger::TaggerConfig::from_config(&fulgorart_core::config::get().tagger);
    let labels = Wd14LabelIndex::load(&settings.labels_path)?;
    let tagger = Wd14Tagger::from_config(&settings)?;

    loop {
        let jobs = db.get_pending_tag_jobs_with_keys(batch_size).await?;
        if jobs.is_empty() {
            report!("no_uploaded_tag_jobs");
            break;
        }

        for job in &jobs {
            db.update_tag_job_status(job.job_id, "running", None)
                .await?;
        }

        for job in &jobs {
            let result = async {
                let key = job
                    .s3_key_base
                    .strip_prefix("r2://")
                    .unwrap_or(&job.s3_key_base);
                let bytes = r2
                    .download(key)
                    .await
                    .with_context(|| format!("Failed to download '{}'", key))?;
                apply_job_tags(db, &labels, &tagger, job, &bytes).await
            }
            .await;

            match result {
                Ok(()) => {
                    db.update_tag_job_status(job.job_id, "tagged", None).await?;
                    report!("tagged image_id={} key={}", job.image_id, job.s3_key_base);
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    db.update_tag_job_status(job.job_id, "failed", Some(&message))
                        .await?;
                    report_error!(
                        "tag_job_failed job_id={} image_id={} error={}",
                        job.job_id, job.image_id, message
                    );
                }
            }
        }

        if (jobs.len() as i64) < batch_size {
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prediction(tag_id: i64, category_id: i32, score: f32) -> TagPrediction {
        TagPrediction {
            tag_id,
            category_id,
            score,
        }
    }

    #[test]
    fn keeps_only_the_top_rating() {
        let kept = keep_top_rating(vec![
            prediction(9_000, 9, 0.02),  // general
            prediction(9_001, 9, 0.96),  // sensitive
            prediction(9_002, 9, 0.03),  // questionable
            prediction(9_003, 9, 0.001), // explicit
            prediction(1, 0, 0.99),
            prediction(2, 4, 0.80),
        ]);
        let ids: Vec<i64> = kept.iter().map(|p| p.tag_id).collect();
        assert_eq!(ids, [9_001, 1, 2]);
    }

    #[test]
    fn no_ratings_leaves_predictions_alone() {
        let kept = keep_top_rating(vec![prediction(1, 0, 0.5), prediction(2, 4, 0.9)]);
        assert_eq!(kept.len(), 2);
    }
}
