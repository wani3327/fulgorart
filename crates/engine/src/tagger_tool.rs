//! Queue workers and prediction-only inputs share the same WD14 runtime.
use std::{sync::Arc, time::Duration};

use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use fulgorart_storage::{R2Client, R2Config};
use fulgorart_tagger::{TagPrediction, Wd14Tagger};
use serde_json::json;

pub async fn run(args: crate::TagArgs) -> Result<()> {
    #[cfg(any(feature = "sqlite", feature = "remote"))]
    if args.input.is_empty() {
        let backend = crate::backend::connect(false).await?;
        return queue::run(args, backend.repo.as_ref(), backend.storage.as_ref()).await;
    }

    let model = load().await?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()?;
    let mut storage = None;
    let mut failures = 0;
    for input in args.input {
        let key = output_key(&input);
        let result = async {
            let bytes = read_input(&input, &http, &mut storage).await?;
            predict(model.clone(), bytes).await
        }
        .await;
        let line = match result {
            Ok(tags) => json!({"key":key, "tags":tags}),
            Err(error) => {
                failures += 1;
                json!({"key":key, "error":error.to_string()})
            }
        };
        if !crate::session::emit(crate::session::Event::Prediction(line.clone())) {
            println!("{line}");
        }
    }
    ensure!(failures == 0, "{failures} prediction(s) failed");
    Ok(())
}

fn is_url(input: &str) -> bool {
    // Recognize malformed HTTP URLs too, so they cannot fall back to
    // unredacted file names in JSONL. Keep raw R2 keys and local paths intact.
    input.split_once(':').is_some_and(|(scheme, _)| {
        let scheme = scheme.trim().replace(['\t', '\r', '\n'], "");
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

// URL queries can contain signed grants. Do not echo those into JSONL or errors.
fn output_key(input: &str) -> String {
    if is_url(input) {
        let Ok(mut url) = reqwest::Url::parse(input.trim()) else {
            return "invalid URL".into();
        };
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        return url.into();
    }
    input.strip_prefix("r2://").unwrap_or(input).to_string()
}

async fn read_input(
    input: &str,
    http: &reqwest::Client,
    storage: &mut Option<R2Client>,
) -> Result<Bytes> {
    if let Some(key) = input.strip_prefix("r2://") {
        ensure!(!key.is_empty(), "Expected an R2 object key");
        if storage.is_none() {
            let config = crate::session::CURRENT
                .try_with(|s| s.r2.clone())
                .unwrap_or_else(|_| R2Config::from_config(&fulgorart_core::config::get().storage));
            ensure!(!config.access_key_id.is_empty() && !config.secret_access_key.is_empty(),
            "r2:// inputs require FULGORART_R2_ACCESS_KEY_ID and FULGORART_R2_SECRET_ACCESS_KEY");
            *storage = Some(R2Client::new(&config).await?);
        }
        return storage
            .as_ref()
            .context("Missing R2 client")?
            .download(key)
            .await;
    }
    if is_url(input) {
        return http
            .get(input.trim())
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| anyhow::anyhow!("HTTP image request failed"))?
            .bytes()
            .await
            .map_err(|_| anyhow::anyhow!("Cannot read HTTP image"));
    }
    Ok(tokio::fs::read(input)
        .await
        .context("Cannot read image file")?
        .into())
}

// Keep the async executor available for heartbeats during loading and inference.
async fn load() -> Result<Arc<Wd14Tagger>> {
    let config = crate::session::CURRENT
        .try_with(|s| fulgorart_tagger::TaggerConfig::from_config(&s.config.tagger))
        .unwrap_or_else(|_| {
            fulgorart_tagger::TaggerConfig::from_config(&fulgorart_core::config::get().tagger)
        });
    Ok(Arc::new(
        tokio::task::spawn_blocking(move || Wd14Tagger::from_config(&config)).await??,
    ))
}

async fn predict(model: Arc<Wd14Tagger>, bytes: Bytes) -> Result<Vec<TagPrediction>> {
    tokio::task::spawn_blocking(move || model.tag(&bytes)).await?
}

#[cfg(any(feature = "sqlite", feature = "remote"))]
mod queue {
    use super::*;
    use fulgorart_core::repository::{
        Prediction, TagFailure, TagJob, TagRepository, TagResult, RENEW_SECONDS,
    };
    use fulgorart_storage::{download_signed, original_key};
    use fulgorart_tagger::CAT_RATING;
    use tokio::time::{Instant, Interval};

    pub(super) async fn run(
        args: crate::TagArgs,
        repo: &dyn TagRepository,
        storage: Option<&fulgorart_storage::MediaStorage>,
    ) -> Result<()> {
        let mut model = None;
        let mut batches = 0u64;
        let mut failures = 0u64;
        while args
            .max_batches
            .is_none_or(|limit| batches < u64::from(limit))
        {
            let mut jobs = repo.claim_tag_jobs(args.batch_size).await?;
            if jobs.is_empty() {
                break;
            }
            batches += 1;
            let period = Duration::from_secs(RENEW_SECONDS);
            let mut timer = tokio::time::interval_at(Instant::now() + period, period);
            if model.is_none() {
                model = Some(maintain(repo, &mut jobs, &mut timer, load()).await??);
            }
            let model = model.as_ref().context("Missing model")?;
            while let Some(job) = jobs.first().cloned() {
                let work = classify(model, storage, &job);
                let outcome = maintain(repo, &mut jobs, &mut timer, work).await?;
                // A trashed image or lost lease can disappear during inference.
                let Some(i) = jobs.iter().position(|j| j.lease.id == job.lease.id) else {
                    continue;
                };
                jobs.remove(i);
                match outcome {
                    Ok(predictions) => {
                        repo.complete_tag_job(TagResult {
                            lease: job.lease,
                            predictions,
                        })
                        .await?;
                        report!("tagged image_id={}", job.image_id);
                    }
                    Err(error) => {
                        failures += 1;
                        let message = error.to_string().chars().take(512).collect::<String>();
                        report_error!("tag_job_failed image_id={} error={message}", job.image_id);
                        repo.fail_tag_job(TagFailure {
                            lease: job.lease,
                            message,
                        })
                        .await?;
                    }
                }
            }
        }
        ensure!(failures == 0, "{failures} tagging job(s) failed");
        Ok(())
    }

    /// Keep polling a single pinned task across renewals. The timer spans the
    /// whole batch, including model startup and short consecutive jobs.
    async fn maintain<T>(
        repo: &dyn TagRepository,
        jobs: &mut Vec<TagJob>,
        timer: &mut Interval,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                _ = timer.tick() => {
                    let leases = jobs.iter().map(|job| job.lease.clone()).collect();
                    *jobs = repo.renew_tag_jobs(leases).await?;
                }
                output = &mut work => return Ok(output),
            }
        }
    }

    async fn classify(
        model: &Arc<Wd14Tagger>,
        storage: Option<&fulgorart_storage::MediaStorage>,
        job: &TagJob,
    ) -> Result<Vec<Prediction>> {
        let bytes = match &job.download {
            Some(grant) => download_signed(grant).await?,
            None => {
                storage
                    .context("Missing download grant")?
                    .download(&original_key(&job.key))
                    .await?
            }
        };
        let tags = predict(model.clone(), bytes).await?;
        keep_top_rating(tags)
            .map(|tag| {
                Ok(Prediction {
                    name: model
                        .label_name(tag.tag_id)
                        .context("Unknown WD14 tag")?
                        .to_string(),
                    category: match tag.category_id {
                        1 => "artist",
                        4 => "character",
                        5 => "meta",
                        CAT_RATING => "rating",
                        _ => "general",
                    }
                    .to_string(),
                    score: tag.score.into(),
                })
            })
            .collect()
    }

    fn keep_top_rating(tags: Vec<TagPrediction>) -> impl Iterator<Item = TagPrediction> {
        let best = tags
            .iter()
            .filter(|t| t.category_id == CAT_RATING)
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .map(|t| t.tag_id);
        tags.into_iter()
            .filter(move |t| t.category_id != CAT_RATING || Some(t.tag_id) == best)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use fulgorart_core::repository::Lease;
        use tokio::sync::Notify;

        #[test]
        fn saves_only_highest_rating_and_keeps_other_labels() {
            let tags = [(1, 9, 0.5), (2, 0, 0.6), (3, 9, 0.9), (4, 9, 0.4)].map(
                |(tag_id, category_id, score)| TagPrediction {
                    tag_id,
                    category_id,
                    score,
                },
            );
            let ids = keep_top_rating(tags.into())
                .map(|t| t.tag_id)
                .collect::<Vec<_>>();
            assert_eq!(ids, [2, 3]);
        }

        struct Heartbeat(Notify);

        #[async_trait::async_trait]
        impl TagRepository for Heartbeat {
            async fn renew_tag_jobs(&self, leases: Vec<Lease>) -> Result<Vec<TagJob>> {
                assert_eq!(leases.len(), 2);
                self.0.notify_one();
                // The second image has been trashed. Only refresh the first.
                Ok(vec![TagJob {
                    lease: leases[0].clone(),
                    image_id: 1,
                    key: "fresh".into(),
                    download: None,
                }])
            }
            async fn claim_tag_jobs(&self, _: u32) -> Result<Vec<TagJob>> {
                unreachable!()
            }
            async fn complete_tag_job(&self, _: TagResult) -> Result<()> {
                unreachable!()
            }
            async fn fail_tag_job(&self, _: TagFailure) -> Result<()> {
                unreachable!()
            }
        }

        #[tokio::test]
        async fn renews_outstanding_batch_and_replaces_grants_during_work() {
            let repo = Heartbeat(Notify::new());
            let mut jobs = (1..=2)
                .map(|id| TagJob {
                    lease: Lease {
                        id,
                        token: "token".into(),
                    },
                    image_id: id,
                    key: "old".into(),
                    download: None,
                })
                .collect();
            let mut timer = tokio::time::interval(Duration::from_secs(RENEW_SECONDS));
            let waiting = maintain(&repo, &mut jobs, &mut timer, repo.0.notified());
            tokio::time::timeout(Duration::from_secs(1), waiting)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].key, "fresh");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_output_keys() {
        assert_eq!(output_key("r2://images/1/original"), "images/1/original");
        assert_eq!(output_key("image.png"), "image.png");
        assert_eq!(output_key("r2://raw key?value"), "raw key?value");
        assert_eq!(
            output_key("  HtTpS://user:secret@host/photo?token=secret  "),
            "https://host/photo"
        );
        assert_eq!(
            output_key("  HtTpS://user:secret@[?token=secret"),
            "invalid URL"
        );
        assert_eq!(
            output_key("http ://user:secret@host?key=secret"),
            "invalid URL"
        );
        assert_eq!(
            output_key("https://user:password@host/image?signature=secret#secret"),
            "https://host/image"
        );
    }
}
