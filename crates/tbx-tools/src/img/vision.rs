//! Shared image preparation for vision-capable AI providers.

use anyhow::{anyhow, bail, Context as _};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader};
use std::io::Cursor;
use std::path::Path;
use tbx_ai_core::ImageInput;

/// Maximum image dimension sent to a vision model.
pub(crate) const MAX_VISION_DIMENSION: u32 = 1600;

/// Decode an image, apply EXIF orientation, downscale it, and encode it as PNG.
pub(crate) fn prepare_image(path: &Path) -> anyhow::Result<ImageInput> {
    let reader = ImageReader::open(path)
        .with_context(|| format!("cannot open {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("cannot read image header for {}", path.display()))?;

    let mut decoder = reader
        .into_decoder()
        .map_err(|error| anyhow!("cannot decode {}: {error}", path.display()))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| anyhow!("cannot decode {}: {error}", path.display()))?;
    image.apply_orientation(orientation);

    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        bail!("image has zero dimensions: {}", path.display());
    }

    let image = if width > MAX_VISION_DIMENSION || height > MAX_VISION_DIMENSION {
        image.resize(
            MAX_VISION_DIMENSION,
            MAX_VISION_DIMENSION,
            FilterType::Lanczos3,
        )
    } else {
        image
    };

    let mut cursor = Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|error| anyhow!("cannot encode {} as PNG: {error}", path.display()))?;

    Ok(ImageInput::new(cursor.into_inner(), "image/png"))
}
