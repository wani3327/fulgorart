mod config;

use anyhow::{Context, Result};
pub use config::TaggerConfig;
use ndarray::Array4;
use ort::{
    session::{builder::GraphOptimizationLevel, Session},
    value::Tensor,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Category IDs used in the WD14 `selected_tags.csv`.
const CAT_CHARACTER: i32 = 4;
pub const CAT_RATING: i32 = 9;
const WD14_INPUT_SIZE: u32 = 448;

static ORT_ENVIRONMENT: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagPrediction {
    pub tag_id: i64,
    pub category_id: i32,
    pub score: f32,
}

#[derive(Deserialize)]
struct LabelEntry {
    tag_id: i64,
    name: String,
    category: i32,
}

impl LabelEntry {
    fn passes(&self, score: f32, general: f32, character: f32) -> bool {
        match self.category {
            CAT_RATING => true,
            CAT_CHARACTER => score >= character,
            _ => score >= general,
        }
    }
}

/// WD14 tagger backed by an ONNX model via `ort`.
///
/// At runtime, `libonnxruntime.so` (or `onnxruntime.dll` on Windows) must be
/// on `LD_LIBRARY_PATH` / `PATH`.  Download the appropriate ONNX Runtime
/// release from <https://github.com/microsoft/onnxruntime/releases> and place
/// it next to the binary or in a system library path.
pub struct Wd14Tagger {
    session: Mutex<Session>,
    /// All tag labels including the leading rating rows.
    labels: Vec<LabelEntry>,
    /// Minimum score for general / meta tags to be included.
    general_threshold: f32,
    /// Minimum score for character / copyright tags to be included.
    character_threshold: f32,
    label_indices: HashMap<i64, usize>,
}

impl Wd14Tagger {
    /// Load the ONNX model and the labels CSV.
    ///
    /// `labels_path` must point to a WD14 `selected_tags.csv` with columns
    /// `tag_id,name,category[,count]`. Ratings remain in the raw output.
    pub fn new(
        model_path: &str,
        labels_path: &str,
        general_threshold: f32,
        character_threshold: f32,
    ) -> Result<Self> {
        tracing::info!(model_path, labels_path, "Loading WD14 ONNX model");

        let environment = ORT_ENVIRONMENT
            .get_or_init(|| {
                ort::init()
                    .with_telemetry(false)
                    .build()
                    .map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(|error| anyhow::anyhow!("Failed to create ONNX environment: {error}"))?
            .clone();

        let session = Session::builder(&environment)
            .map_err(|e| anyhow::anyhow!("Failed to create ONNX session builder: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow::anyhow!("Failed to set optimization level: {e}"))?
            .commit_from_file(model_path)
            .map_err(|e| anyhow::anyhow!("Failed to load ONNX model from '{model_path}': {e}"))?;

        let labels = csv::Reader::from_path(labels_path)
            .with_context(|| format!("Cannot open labels CSV '{labels_path}'"))?
            .deserialize::<LabelEntry>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("Failed to parse labels CSV")?;
        let label_indices = labels
            .iter()
            .enumerate()
            .map(|(i, label)| (label.tag_id, i))
            .collect();
        tracing::info!(label_count = labels.len(), "WD14 model loaded");

        Ok(Wd14Tagger {
            session: Mutex::new(session),
            labels,
            general_threshold,
            character_threshold,
            label_indices,
        })
    }

    pub fn from_env() -> Result<Self> {
        let config = config::TaggerConfig::from_env();
        Self::new(
            &config.model_path,
            &config.labels_path,
            config.general_threshold,
            config.character_threshold,
        )
    }

    pub fn label_name(&self, tag_id: i64) -> Option<&str> {
        self.label_indices
            .get(&tag_id)
            .map(|&i| self.labels[i].name.as_str())
    }

    /// Decode, pad to square, resize to 448×448, and convert to a BGR
    /// float32 tensor with shape `[1, 448, 448, 3]` (NHWC layout).
    fn preprocess(image_bytes: &[u8]) -> Result<Array4<f32>> {
        use image::{imageops, DynamicImage, Rgb, RgbImage};

        let img: DynamicImage =
            image::load_from_memory(image_bytes).context("Failed to decode image")?;
        let img = img.into_rgb8();
        // A narrow strip can be cheap to decode but enormous when squared.
        // Bound both the padded canvas and Lanczos intermediate. Block averaging
        // writes directly into the destination, even for very wide originals.
        const MAX_CANVAS: u32 = 2048;
        let longest = img.width().max(img.height());
        let img = if longest > MAX_CANVAS {
            let fit = |n: u32| {
                let scaled = u64::from(n) * u64::from(WD14_INPUT_SIZE);
                ((scaled + u64::from(longest) / 2) / u64::from(longest)).max(1) as u32
            };
            imageops::thumbnail(&img, fit(img.width()), fit(img.height()))
        } else {
            img
        };
        let (w, h) = img.dimensions();

        // Pad to square with a white background.
        let max_dim = w.max(h);
        let mut canvas = RgbImage::from_pixel(max_dim, max_dim, Rgb([255u8, 255, 255]));
        let x_off = (max_dim - w) / 2;
        let y_off = (max_dim - h) / 2;
        imageops::overlay(&mut canvas, &img, i64::from(x_off), i64::from(y_off));

        // Resize to the model's expected input size.
        let resized = imageops::resize(
            &canvas,
            WD14_INPUT_SIZE,
            WD14_INPUT_SIZE,
            imageops::FilterType::Lanczos3,
        );

        // Build NHWC tensor in BGR order (matching the original WD14 pipeline).
        let size = WD14_INPUT_SIZE as usize;
        let mut tensor = Array4::<f32>::zeros((1, size, size, 3));
        for y in 0..size {
            for x in 0..size {
                let px = resized.get_pixel(x as u32, y as u32);
                tensor[[0, y, x, 0]] = f32::from(px[2]); // B
                tensor[[0, y, x, 1]] = f32::from(px[1]); // G
                tensor[[0, y, x, 2]] = f32::from(px[0]); // R
            }
        }
        Ok(tensor)
    }

    pub fn tag(&self, image_bytes: &[u8]) -> Result<Vec<TagPrediction>> {
        let array = Self::preprocess(image_bytes)?;

        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow::anyhow!("ONNX session mutex poisoned"))?;

        let input_name = session
            .inputs()
            .first()
            .context("ONNX model has no inputs")?
            .name()
            .to_string();

        let ort_tensor = Tensor::from_array(array)
            .map_err(|e| anyhow::anyhow!("Failed to create ONNX input tensor: {e}"))?;

        let outputs = session
            .run(ort::inputs![input_name.as_str() => ort_tensor])
            .map_err(|e| anyhow::anyhow!("ONNX inference failed: {e}"))?;

        if outputs.len() == 0 {
            anyhow::bail!("ONNX model produced no outputs");
        }
        let (_, scores) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("Failed to extract output tensor: {e}"))?;

        anyhow::ensure!(
            scores.len() == self.labels.len(),
            "Model and labels disagree on the number of tags"
        );
        let mut predictions = Vec::new();
        for (label, &score) in self.labels.iter().zip(scores) {
            anyhow::ensure!(score.is_finite(), "Invalid model score");
            if label.passes(score, self.general_threshold, self.character_threshold) {
                predictions.push(TagPrediction {
                    tag_id: label.tag_id,
                    category_id: label.category,
                    score,
                });
            }
        }

        // Sort descending by score for easier inspection.
        predictions.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(predictions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_strips_fit_the_model_without_a_source_sized_square() {
        for (width, height) in [(1, 100_000), (100_000, 1)] {
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(width, height, image::Rgb([1, 2, 3]))
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            let input = Wd14Tagger::preprocess(png.get_ref()).unwrap();
            assert_eq!(input.shape(), &[1, 448, 448, 3]);
            assert_eq!(input[[0, 0, 0, 0]], 255.);
            assert_eq!(input[[0, 223, 223, 0]], 3.);
            assert_eq!(input[[0, 223, 223, 2]], 1.);
        }
    }

    #[test]
    fn ratings_bypass_thresholds_and_characters_have_a_higher_cutoff() {
        let passes = |category, score| {
            LabelEntry {
                tag_id: 1,
                category,
                name: "tag".into(),
            }
            .passes(score, 0.35, 0.75)
        };
        assert!(passes(9, 0.01));
        assert!(passes(0, 0.35));
        assert!(!passes(0, 0.34));
        assert!(!passes(4, 0.74));
        assert!(passes(4, 0.75));
    }
}
