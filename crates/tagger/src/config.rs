#[derive(Debug, Clone)]
pub struct TaggerConfig {
    pub model_path: String,
    pub labels_path: String,
    pub general_threshold: f32,
    pub character_threshold: f32,
}

impl TaggerConfig {
    pub fn from_config(settings: &fulgorart_core::config::Tagger) -> Self {
        // The container ships a SwinV2 model. Native installations historically
        // use the ConvNext model under ./models.
        let bundled = std::path::Path::new("/app/wd-swinv2.onnx").is_file();
        let (model, labels) = if bundled {
            ("/app/wd-swinv2.onnx", "/app/selected_tags.csv")
        } else {
            ("./models/wd14-convnext.onnx", "./models/selected_tags.csv")
        };
        Self {
            model_path: settings.model_path.clone().unwrap_or_else(|| model.into()),
            labels_path: settings
                .labels_path
                .clone()
                .unwrap_or_else(|| labels.into()),
            general_threshold: settings.general_threshold.unwrap_or(0.35),
            character_threshold: settings.character_threshold.unwrap_or(0.75),
        }
    }
}
