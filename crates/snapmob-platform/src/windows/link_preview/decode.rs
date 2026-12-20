use std::io::Cursor;

use image::{DynamicImage, ImageReader, Limits, imageops::FilterType};
use snapmob_core::domain::RgbaImage;

const MAX_DECODE_DIM: u32 = 4096;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const FAVICON_SIDE: u32 = 32;
const MAX_OG_WIDTH: u32 = 640;
const MAX_OG_HEIGHT: u32 = 360;

fn decode_bounded_dynamic(bytes: &[u8]) -> Option<DynamicImage> {
    if bytes.is_empty() {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

pub(super) fn decode_favicon_32(bytes: &[u8]) -> Option<RgbaImage> {
    let decoded = decode_bounded_dynamic(bytes)?;
    let rgba = decoded.to_rgba8();
    let resized = if rgba.dimensions() == (FAVICON_SIDE, FAVICON_SIDE) {
        rgba
    } else {
        image::imageops::resize(&rgba, FAVICON_SIDE, FAVICON_SIDE, FilterType::Triangle)
    };
    let (width, height) = resized.dimensions();
    RgbaImage::new(width, height, resized.into_raw()).ok()
}

pub(super) fn decode_og_image_bounded(bytes: &[u8]) -> Option<RgbaImage> {
    let decoded = decode_bounded_dynamic(bytes)?;
    let resized = if decoded.width() > MAX_OG_WIDTH || decoded.height() > MAX_OG_HEIGHT {
        decoded.resize(MAX_OG_WIDTH, MAX_OG_HEIGHT, FilterType::Triangle)
    } else {
        decoded
    };
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    RgbaImage::new(width, height, rgba.into_raw()).ok()
}
