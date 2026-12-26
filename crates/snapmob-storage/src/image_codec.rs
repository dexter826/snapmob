use std::io::{Cursor, Write};

use snapmob_core::domain::RgbaImage;
use zeroize::Zeroizing;

use crate::{StorageError, fs_util::BoundedZeroizingWriter};

const MIB: usize = 1024 * 1024;
pub(crate) const MAX_PIXELS_BYTES: usize = 128 * MIB;
pub(crate) const MAX_IMAGE_SIDE: u32 = 16_384;

pub(crate) fn decode_png(
    bytes: &[u8],
    max_side: u32,
    max_pixels_bytes: usize,
) -> Result<RgbaImage, StorageError> {
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: 8 * MIB });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let header = decoder.read_header_info()?;
    let (width, height) = header.size();
    let size = rgba_size(width, height, max_side, max_pixels_bytes)?;
    if header.color_type != png::ColorType::Rgba || header.bit_depth != png::BitDepth::Eight {
        return Err(StorageError::InvalidImage);
    }
    let mut reader = decoder.read_info()?;
    if reader.output_buffer_size() != Some(size) || reader.info().animation_control.is_some() {
        return Err(StorageError::InvalidImage);
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size)?;
    pixels.resize(size, 0);
    reader.next_frame(&mut pixels)?;
    reader.finish()?;
    Ok(RgbaImage::new(width, height, pixels)?)
}

pub(crate) fn encode_png(
    image: &RgbaImage,
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    rgba_size(
        image.width(),
        image.height(),
        MAX_IMAGE_SIDE,
        MAX_PIXELS_BYTES,
    )?;
    let hint = (image.rgba().len() / 4).clamp(1024, 64 * 1024);
    let mut output = BoundedZeroizingWriter::with_capacity_hint(limit, hint)?;
    let result = (|| -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(&mut output, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;
        stream.write_all(image.rgba())?;
        stream.finish()?;
        writer.finish()
    })();
    if output.exceeded() {
        return Err(StorageError::ImageExceedsLimit);
    }
    if let Some(err) = output.take_allocation_error() {
        return Err(StorageError::Allocation(err));
    }
    result?;
    Ok(output.into_inner())
}

pub(crate) fn rgba_size(
    width: u32,
    height: u32,
    max_side: u32,
    max_pixels_bytes: usize,
) -> Result<usize, StorageError> {
    let size = u64::from(width) * u64::from(height);
    if width > max_side || height > max_side || size > max_pixels_bytes as u64 / 4 {
        return Err(StorageError::ImageExceedsLimit);
    }
    usize::try_from(size * 4).map_err(|_| StorageError::ImageExceedsLimit)
}

#[cfg(test)]
mod tests {
    use super::{MAX_IMAGE_SIDE, MAX_PIXELS_BYTES, decode_png, encode_png};
    use crate::StorageError;
    use snapmob_core::domain::RgbaImage;

    fn encode_raw_png(color: png::ColorType, pixels: &[u8], animated: bool) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut encoder = png::Encoder::new(&mut buf, 2, 2);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        if animated {
            encoder.set_animated(2, 0).expect("set animated");
        }
        let mut writer = encoder.write_header().expect("write header");
        writer.write_image_data(pixels).expect("write first frame");
        if animated {
            writer.write_image_data(pixels).expect("write second frame");
        }
        writer.finish().expect("finish png");
        buf
    }

    #[test]
    fn decode_png_rejects_non_rgba8_apng_and_corrupt_streams() {
        let rgb = encode_raw_png(png::ColorType::Rgb, &[12u8; 2 * 2 * 3], false);
        assert!(matches!(
            decode_png(&rgb, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES),
            Err(StorageError::InvalidImage)
        ));

        let gray = encode_raw_png(png::ColorType::Grayscale, &[99u8; 2 * 2], false);
        assert!(matches!(
            decode_png(&gray, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES),
            Err(StorageError::InvalidImage)
        ));

        let apng = encode_raw_png(png::ColorType::Rgba, &[200u8; 2 * 2 * 4], true);
        assert!(matches!(
            decode_png(&apng, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES),
            Err(StorageError::InvalidImage)
        ));

        let valid = RgbaImage::new(2, 2, vec![55u8; 16]).expect("rgba");
        let encoded = encode_png(&valid, 4096).expect("encode valid");
        let truncated = &encoded[..encoded.len() / 2];
        assert!(matches!(
            decode_png(truncated, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES),
            Err(StorageError::PngDecode(_))
        ));
        assert!(matches!(
            decode_png(b"not a png at all", MAX_IMAGE_SIDE, MAX_PIXELS_BYTES),
            Err(StorageError::PngDecode(_))
        ));
    }
}
