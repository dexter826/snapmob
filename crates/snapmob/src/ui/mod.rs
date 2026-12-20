use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, RgbaImage as ImageRgbaBuffer};
use snapmob_core::domain::RgbaImage;

pub mod assets;
pub mod components;
pub mod theme;
pub mod views;

/// Converts top-down straight-alpha RGBA8 pixels into a GPUI `RenderImage` (BGRA8).
#[must_use]
pub fn rgba_to_render_image(image: &RgbaImage) -> Option<Arc<RenderImage>> {
    let mut bgra = image.rgba().to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = ImageRgbaBuffer::from_raw(image.width(), image.height(), bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}
