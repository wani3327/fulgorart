pub mod config;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    Pixiv,
    Twitter,
}

impl std::fmt::Display for SourceType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceType::Pixiv => write!(f, "pixiv"),
            SourceType::Twitter => write!(f, "twitter"),
        }
    }
}

impl std::str::FromStr for SourceType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pixiv" => Ok(SourceType::Pixiv),
            "twitter" => Ok(SourceType::Twitter),
            _ => Err(anyhow::anyhow!("Unknown source type: {s}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagSource {
    Wd14,
    Manual,
}

impl std::fmt::Display for TagSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TagSource::Wd14 => write!(f, "wd14"),
            TagSource::Manual => write!(f, "manual"),
        }
    }
}

impl std::str::FromStr for TagSource {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "wd14" => Ok(TagSource::Wd14),
            "manual" => Ok(TagSource::Manual),
            _ => Err(anyhow::anyhow!("Unknown tag source: {s}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Uploading,
    Uploaded,
    Running,
    Tagged,
    Failed,
}

impl std::fmt::Display for JobStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobStatus::Uploading => write!(f, "uploading"),
            JobStatus::Uploaded => write!(f, "uploaded"),
            JobStatus::Running => write!(f, "running"),
            JobStatus::Tagged => write!(f, "tagged"),
            JobStatus::Failed => write!(f, "failed"),
        }
    }
}

impl std::str::FromStr for JobStatus {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "uploading" => Ok(JobStatus::Uploading),
            "uploaded" => Ok(JobStatus::Uploaded),
            "running" => Ok(JobStatus::Running),
            "tagged" => Ok(JobStatus::Tagged),
            "failed" => Ok(JobStatus::Failed),
            _ => Err(anyhow::anyhow!("Unknown job status: {s}")),
        }
    }
}
pub mod repository;

/// Keep JSON Lines on stdout and prevent SDK and HTTP wire traces from
/// disclosing authorization headers or signed request URLs at high verbosity.
pub fn init_logging(default: &str) {
    use tracing_subscriber::{filter::filter_fn, prelude::*, EnvFilter};
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| default.into()))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter_fn(|m| m.target().starts_with("fulgorart_"))),
        )
        .init();
}
