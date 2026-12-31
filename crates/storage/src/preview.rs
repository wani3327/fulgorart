//! Validate the image and produce the upload previews in a single decode.

use std::io::{BufRead, Seek};

use anyhow::{ensure, Context, Result};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, RgbaImage};
use jpeg_decoder::{CodingProcess, PixelFormat};

const THUMBNAIL_WIDTH: u32 = 480;
const CAROUSEL_WIDTH: u32 = 1280;
const CAROUSEL_QUALITY: f32 = 82.;
const WEBP_QUALITY: f32 = 60.;

pub struct Preview {
    pub width: u32,
    pub height: u32,
    pub content_type: &'static str,
    pub thumbnail: Vec<u8>,
    pub carousel: Option<Vec<u8>>,
}

fn size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    // Limit very tall strips to four times the target width.
    let scale = (max_width as f64 / width as f64)
        .min((4 * max_width) as f64 / height as f64)
        .min(1.);
    (
        (width as f64 * scale).round().max(1.) as u32,
        (height as f64 * scale).round().max(1.) as u32,
    )
}

pub fn image_preview<R: BufRead + Seek>(mut input: R, max_alloc: u64) -> Result<Preview> {
    let format = ImageReader::new(&mut input)
        .with_guessed_format()?
        .format()
        .context("unknown image format")?;
    let (width, height, carousel) = match format {
        ImageFormat::Jpeg => jpeg(input, max_alloc)?,
        ImageFormat::Png => png_preview(input, max_alloc)?,
        _ => full_decode(input, format, max_alloc)?,
    };
    let (tw, th) = size(width, height, THUMBNAIL_WIDTH);
    let thumbnail = carousel.thumbnail_exact(tw, th).into_rgba8();
    let carousel = carousel.into_rgba8();
    let encode = |img: &RgbaImage, quality| {
        webp::Encoder::from_rgba(img.as_raw(), img.width(), img.height())
            .encode(quality)
            .to_vec()
    };
    Ok(Preview {
        width,
        height,
        content_type: format.to_mime_type(),
        thumbnail: encode(&thumbnail, WEBP_QUALITY),
        carousel: Some(encode(&carousel, CAROUSEL_QUALITY)),
    })
}

fn full_decode<R: BufRead + Seek>(
    input: R,
    format: ImageFormat,
    max_alloc: u64,
) -> Result<(u32, u32, DynamicImage)> {
    let mut reader = ImageReader::with_format(input, format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    let decoded = reader.decode()?;
    let (w, h) = decoded.dimensions();
    let (tw, th) = size(w, h, CAROUSEL_WIDTH);
    Ok((w, h, decoded.thumbnail_exact(tw, th)))
}

fn jpeg<R: BufRead + Seek>(mut input: R, max_alloc: u64) -> Result<(u32, u32, DynamicImage)> {
    let mut decoder = jpeg_decoder::Decoder::new(&mut input);
    decoder.read_info()?;
    let info = decoder.info().context("missing JPEG header")?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    // Progressive JPEG stores full-size coefficient planes even at reduced
    // IDCT resolution. Account for the padded blocks before allocating them.
    let padded_pixels = u64::from(w.next_multiple_of(32)) * u64::from(h.next_multiple_of(32));
    if info.coding_process == CodingProcess::DctProgressive {
        ensure!(
            padded_pixels * 2 * info.pixel_format.pixel_bytes() as u64 <= max_alloc,
            "progressive JPEG exceeds decode memory limit"
        );
    }
    if !matches!(info.pixel_format, PixelFormat::L8 | PixelFormat::RGB24)
        || info.coding_process == CodingProcess::Lossless
    {
        drop(decoder);
        ensure!(
            input.seek(std::io::SeekFrom::End(0))? <= max_alloc,
            "JPEG exceeds decode memory limit"
        );
        input.rewind()?;
        return full_decode(input, ImageFormat::Jpeg, max_alloc);
    }
    let (tw, th) = size(w, h, CAROUSEL_WIDTH);
    let (sw, sh) = decoder.scale(tw as u16, th as u16)?;
    let (sw, sh) = (u32::from(sw), u32::from(sh));
    let bytes = u64::from(sw) * u64::from(sh) * info.pixel_format.pixel_bytes() as u64;
    ensure!(bytes <= max_alloc, "JPEG exceeds decode memory limit");
    decoder.set_max_decoding_buffer_size(usize::try_from(max_alloc).unwrap_or(usize::MAX));
    let pixels = decoder.decode()?;
    let decoded = if info.pixel_format == PixelFormat::L8 {
        image::GrayImage::from_raw(sw, sh, pixels).map(DynamicImage::ImageLuma8)
    } else {
        image::RgbImage::from_raw(sw, sh, pixels).map(DynamicImage::ImageRgb8)
    }
    .context("incomplete JPEG")?;
    Ok((w, h, decoded.thumbnail_exact(tw, th)))
}

fn png_preview<R: BufRead + Seek>(
    mut input: R,
    max_alloc: u64,
) -> Result<(u32, u32, DynamicImage)> {
    let mut decoder = png::Decoder::new_with_limits(
        &mut input,
        png::Limits {
            bytes: usize::try_from(max_alloc).unwrap_or(usize::MAX),
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    if reader.info().interlaced || reader.info().animation_control.is_some() {
        drop(reader);
        input.rewind()?;
        return full_decode(input, ImageFormat::Png, max_alloc);
    }
    let (w, h) = reader.info().size();
    let (tw, th) = size(w, h, CAROUSEL_WIDTH);
    let channels = reader.output_color_type().0.samples();
    ensure!(
        u64::from(w) * channels as u64 * 3 <= max_alloc,
        "PNG row exceeds decode memory limit"
    );
    let mut thumb = RgbaImage::new(tw, th);
    // Each source pixel contributes to one output box. Accumulate just one
    // thumbnail row at a time, weighting color by alpha to avoid dark fringes.
    let mut sums = vec![[0_u64; 5]; tw as usize];
    let mut y = 0;
    for ty in 0..th {
        sums.fill([0; 5]);
        let end_y = u64::from(ty + 1) * u64::from(h) / u64::from(th);
        while y < end_y {
            let row = reader.next_row()?.context("incomplete PNG")?;
            let mut pixels = row.data().chunks_exact(channels);
            let mut x = 0;
            for (tx, sum) in sums.iter_mut().enumerate() {
                let end_x = (tx as u64 + 1) * u64::from(w) / u64::from(tw);
                for pixel in pixels.by_ref().take((end_x - x) as usize) {
                    let (r, g, b, a) = match pixel {
                        &[v] => (v, v, v, 255),
                        &[v, a] => (v, v, v, a),
                        &[r, g, b] => (r, g, b, 255),
                        &[r, g, b, a] => (r, g, b, a),
                        _ => anyhow::bail!("invalid PNG pixel"),
                    };
                    let a = u64::from(a);
                    sum[0] += u64::from(r) * a;
                    sum[1] += u64::from(g) * a;
                    sum[2] += u64::from(b) * a;
                    sum[3] += a;
                    sum[4] += 1;
                }
                x = end_x;
            }
            y += 1;
        }
        for (tx, &[r, g, b, alpha, n]) in sums.iter().enumerate() {
            let color = |v| ((v + alpha / 2) / alpha.max(1)) as u8;
            thumb.put_pixel(
                tx as u32,
                ty,
                image::Rgba([color(r), color(g), color(b), ((alpha + n / 2) / n) as u8]),
            );
        }
    }
    ensure!(reader.next_row()?.is_none(), "unexpected extra PNG row");
    reader.finish()?;
    Ok((w, h, DynamicImage::ImageRgba8(thumb)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const MIB: u64 = 1024 * 1024;

    fn encode(image: &DynamicImage, format: ImageFormat) -> Cursor<Vec<u8>> {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.set_position(0);
        bytes
    }

    #[test]
    fn large_png_and_jpeg_fit_below_full_frame_size() {
        let original = DynamicImage::new_rgb8(3200, 1600);
        for format in [ImageFormat::Png, ImageFormat::Jpeg] {
            let mut file = encode(&original, format);
            let preview = image_preview(&mut file, 4 * MIB).unwrap();
            assert_eq!((preview.width, preview.height), original.dimensions());
            assert_eq!(preview.content_type, format.to_mime_type());
            let thumbnail =
                image::load_from_memory_with_format(&preview.thumbnail, ImageFormat::WebP).unwrap();
            assert_eq!(thumbnail.dimensions(), (480, 240));
            let carousel = image::load_from_memory_with_format(
                preview.carousel.as_ref().unwrap(),
                ImageFormat::WebP,
            )
            .unwrap();
            assert_eq!(carousel.dimensions(), (1280, 640));
            file.rewind().unwrap();
            let len = file.get_ref().len();
            file.get_mut().truncate(len / 2);
            assert!(image_preview(file, 4 * MIB).is_err());
        }
    }

    #[test]
    fn png_downsampling_preserves_alpha_and_grayscale() {
        let mut pixels = RgbaImage::new(2560, 2);
        for (x, _, color) in pixels.enumerate_pixels_mut() {
            *color = if x % 2 == 0 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 0])
            };
        }
        let input = encode(&DynamicImage::ImageRgba8(pixels), ImageFormat::Png);
        let (_, _, thumb) = png_preview(input, MIB).unwrap();
        assert_eq!(thumb.dimensions(), (1280, 1));
        assert_eq!(thumb.get_pixel(1279, 0), image::Rgba([255, 0, 0, 128]));

        let gray = image::GrayAlphaImage::from_pixel(7, 3, image::LumaA([100, 36]));
        let input = encode(&DynamicImage::ImageLumaA8(gray), ImageFormat::Png);
        let (_, _, thumb) = png_preview(input, MIB).unwrap();
        assert_eq!(thumb.dimensions(), (7, 3));
        assert_eq!(thumb.get_pixel(1, 1), image::Rgba([100, 100, 100, 36]));
    }

    #[test]
    fn fallback_decode_respects_limit_and_small_images_are_not_enlarged() {
        let original = DynamicImage::new_rgba8(640, 480);
        let data = encode(&original, ImageFormat::WebP);
        assert!(image_preview(data.clone(), MIB).is_err());
        assert!(image_preview(data, 16 * MIB).is_ok());
        assert_eq!(size(1, 65535, THUMBNAIL_WIDTH), (1, 1920));
        assert_eq!(size(90, 60, CAROUSEL_WIDTH), (90, 60));
        assert_eq!(size(65535, 1, THUMBNAIL_WIDTH), (480, 1));
    }
}
