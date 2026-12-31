//! Local video probing and animated GIF previews. Keep FFmpeg out of image imports.

use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use fulgorart_storage::Preview;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
#[cfg(not(target_os = "android"))]
use tokio::process::Command;

use super::files;

const EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "ogv", "mpg", "mpeg", "wmv", "flv",
];
// Limit input to local media containers. In particular, never open a playlist
// or fetch a remote resource referenced by a file in an import directory.
#[cfg(not(target_os = "android"))]
const INPUT_OPTIONS: &[&str] = &[
    "-v",
    "error",
    "-threads",
    "1",
    "-protocol_whitelist",
    "file",
    "-format_whitelist",
    "mov,matroska,avi,ogg,mpeg,asf,flv",
];

pub(crate) fn has_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub(super) async fn is_video_input(path: &Path) -> Result<bool> {
    if files::is_image(path) {
        return Ok(false);
    }
    if has_video_extension(path) {
        return Ok(true);
    }
    // An explicitly supplied path may have no extension. Avoid buffering a
    // whole movie just to decide which decoder should handle it.
    let mut header = [0; 32];
    let n = tokio::fs::File::open(path).await?.read(&mut header).await?;
    Ok(image::guess_format(&header[..n]).is_err())
}

// The Android importer stages both outputs using the packaged FFmpeg libraries.
#[cfg(target_os = "android")]
async fn run(tool: &str, _args: &[&str], path: &Path, _output: &[&str]) -> Result<Vec<u8>> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{tool}.tmp"));
    Ok(tokio::fs::read(std::path::PathBuf::from(name)).await?)
}

#[cfg(not(target_os = "android"))]
async fn run(tool: &str, args: &[&str], path: &Path, output: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new(tool);
    cmd.env(
        "TMPDIR",
        fulgorart_core::config::get().data_dir().join("tmp"),
    );
    cmd.kill_on_drop(true)
        .args(INPUT_OPTIONS)
        .args(args)
        .arg("-i")
        .arg(path)
        .args(output);
    let result = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .with_context(|| format!("{tool} timed out"))?
        .with_context(|| format!("could not run {tool}. Install FFmpeg for video import"))?;
    ensure!(
        result.status.success(),
        "{tool} failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize)]
struct Stream {
    width: u32,
    height: u32,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize)]
struct SideData {
    rotation: Option<i32>,
}

#[derive(Deserialize)]
struct Format {
    format_name: String,
    #[serde(default)]
    tags: std::collections::HashMap<String, String>,
}

impl Format {
    fn mime(&self, path: &Path) -> Result<&'static str> {
        // FFprobe reports a comma-separated family of demuxer names.
        let format = self.format_name.split(',').next().unwrap_or_default();
        Ok(match format {
            "mov"
                if self
                    .tags
                    .get("major_brand")
                    .is_some_and(|b| b.trim() == "qt") =>
            {
                "video/quicktime"
            }
            "mov" => "video/mp4",
            "matroska"
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("webm")) =>
            {
                "video/webm"
            }
            "matroska" => "video/x-matroska",
            "avi" => "video/x-msvideo",
            "ogg" => "video/ogg",
            "mpeg" => "video/mpeg",
            "asf" => "video/x-ms-wmv",
            "flv" => "video/x-flv",
            _ => bail!("unsupported video container {}", self.format_name),
        })
    }
}

pub(super) async fn prepare(path: &Path) -> Result<Preview> {
    let path = tokio::fs::canonicalize(path).await?;
    // Uppercase V excludes album art and other attached pictures.
    let info = run("ffprobe", &[
        "-select_streams", "V:0", "-show_entries",
        "stream=width,height:stream_side_data=rotation:format=format_name:format_tags=major_brand",
        "-of", "json",
    ], &path, &[]).await?;
    let probe: Probe = serde_json::from_slice(&info).context("invalid ffprobe output")?;
    let stream = probe.streams.first().context("no video stream")?;
    let (mut width, mut height) = (stream.width, stream.height);
    ensure!(width > 0 && height > 0, "video has no dimensions");
    // FFmpeg and browsers automatically rotate portrait recordings.
    if stream
        .side_data_list
        .iter()
        .any(|s| s.rotation.is_some_and(|r| r.rem_euclid(180) == 90))
    {
        std::mem::swap(&mut width, &mut height);
    }
    let content_type = probe.format.mime(&path)?;

    // Limit decode time before the palette pass, which buffers its inputs.
    let gif = run("ffmpeg", &["-nostdin", "-xerror", "-t", "3"], &path, &[
        "-map", "0:V:0", "-an", "-sn", "-filter_threads", "1", "-vf",
        "fps=8:round=up,scale=w='min(320,iw)':h='min(320,ih)':force_original_aspect_ratio=decrease:flags=lanczos,split[a][b];[a]palettegen=max_colors=128[p];[b][p]paletteuse=dither=bayer",
        "-frames:v", "24", "-loop", "0", "-f", "gif", "pipe:1",
    ]).await?;
    ensure!(
        gif.starts_with(b"GIF89a") && gif.ends_with(b";"),
        "could not decode a GIF preview"
    );

    Ok(Preview {
        width,
        height,
        content_type,
        thumbnail: gif,
        carousel: None,
    })
}
