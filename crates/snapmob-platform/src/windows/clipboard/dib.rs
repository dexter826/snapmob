use std::io::Cursor;

use image::{ImageFormat, ImageReader, Limits};
use snapmob_core::domain::RgbaImage;
use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BI_RGB};

use crate::windows::PlatformError;

pub(super) const MIB: usize = 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 16_384;
const MAX_PIXELS_BYTES: usize = 128 * MIB;
pub(super) const MAX_PNG_BYTES: usize = 136 * MIB;

pub(super) fn decode_png_bounded(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    if bytes.is_empty() || bytes.len() > MAX_PNG_BYTES {
        return Err(PlatformError::InvalidImageData);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_PIXELS_BYTES as u64);

    let mut dim_reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    dim_reader.limits(limits.clone());
    let (width, height) = dim_reader
        .into_dimensions()
        .map_err(|_| PlatformError::InvalidImageData)?;
    validate_image_dimensions(width, height)?;

    let mut decoder = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    decoder.limits(limits);
    let rgba_img = decoder
        .decode()
        .map_err(|_| PlatformError::InvalidImageData)?
        .into_rgba8();
    let (w, h) = rgba_img.dimensions();
    validate_image_dimensions(w, h)?;
    RgbaImage::new(w, h, rgba_img.into_raw()).map_err(|_| PlatformError::InvalidImageData)
}

fn validate_image_dimensions(width: u32, height: u32) -> Result<usize, PlatformError> {
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(PlatformError::InvalidImageData);
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(PlatformError::InvalidImageData)?;
    let byte_len = pixels
        .checked_mul(4)
        .ok_or(PlatformError::InvalidImageData)?;
    if byte_len > MAX_PIXELS_BYTES as u64 {
        return Err(PlatformError::InvalidImageData);
    }
    usize::try_from(byte_len).map_err(|_| PlatformError::InvalidImageData)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, PlatformError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, PlatformError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Result<i32, PlatformError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        u8::try_from(raw).unwrap_or(255)
    } else if max_val == 0 {
        0
    } else {
        let scaled = (u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val);
        u8::try_from(scaled.min(255)).unwrap_or(255)
    }
}

struct ParsedDibHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    bitfields_masks: Option<(u32, u32, u32, u32)>,
    pixel_offset: usize,
    stride: usize,
    rgba_byte_len: usize,
}

fn parse_dib_header(bytes: &[u8]) -> Result<ParsedDibHeader, PlatformError> {
    if bytes.len() < 40 {
        return Err(PlatformError::InvalidImageData);
    }

    let bi_size = read_u32_le(bytes, 0)?;
    let header_size = usize::try_from(bi_size).map_err(|_| PlatformError::InvalidImageData)?;
    if header_size < 40 || header_size > bytes.len() {
        return Err(PlatformError::InvalidImageData);
    }

    let raw_width = read_i32_le(bytes, 4)?;
    let raw_height = read_i32_le(bytes, 8)?;
    let planes = read_u16_le(bytes, 12)?;
    let bit_count = read_u16_le(bytes, 14)?;
    let compression = read_u32_le(bytes, 16)?;
    let clr_used = read_u32_le(bytes, 32)?;

    if raw_width <= 0 || raw_height == 0 || raw_height == i32::MIN || planes != 1 {
        return Err(PlatformError::InvalidImageData);
    }
    let width = u32::try_from(raw_width).map_err(|_| PlatformError::InvalidImageData)?;
    let height = raw_height.unsigned_abs();
    let top_down = raw_height < 0;
    let rgba_byte_len = validate_image_dimensions(width, height)?;

    let (extra_masks_bytes, bitfields_masks) = if compression == BI_RGB.0 {
        if bit_count != 24 && bit_count != 32 {
            return Err(PlatformError::InvalidImageData);
        }
        (0usize, None)
    } else if compression == BI_BITFIELDS.0 {
        if bit_count != 32 {
            return Err(PlatformError::InvalidImageData);
        }
        if header_size >= 56 {
            (
                0usize,
                Some((
                    read_u32_le(bytes, 40)?,
                    read_u32_le(bytes, 44)?,
                    read_u32_le(bytes, 48)?,
                    read_u32_le(bytes, 52)?,
                )),
            )
        } else if header_size == 40 {
            (
                12usize,
                Some((
                    read_u32_le(bytes, 40)?,
                    read_u32_le(bytes, 44)?,
                    read_u32_le(bytes, 48)?,
                    0,
                )),
            )
        } else {
            return Err(PlatformError::InvalidImageData);
        }
    } else {
        return Err(PlatformError::InvalidImageData);
    };

    let palette_bytes = usize::try_from(clr_used)
        .ok()
        .and_then(|c| c.checked_mul(4))
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_offset = header_size
        .checked_add(extra_masks_bytes)
        .and_then(|v| v.checked_add(palette_bytes))
        .ok_or(PlatformError::InvalidImageData)?;

    let width_usize = usize::try_from(width).map_err(|_| PlatformError::InvalidImageData)?;
    let stride = if bit_count == 32 {
        width_usize
            .checked_mul(4)
            .ok_or(PlatformError::InvalidImageData)?
    } else {
        width_usize
            .checked_mul(3)
            .and_then(|b| b.checked_add(3))
            .map(|b| b & !3)
            .ok_or(PlatformError::InvalidImageData)?
    };

    Ok(ParsedDibHeader {
        width,
        height,
        top_down,
        bit_count,
        bitfields_masks,
        pixel_offset,
        stride,
        rgba_byte_len,
    })
}

fn decode_dib_row_bgr24(src_row: &[u8], dst_row: &mut [u8]) -> bool {
    for (src, dst) in src_row
        .as_chunks::<3>()
        .0
        .iter()
        .zip(dst_row.as_chunks_mut::<4>().0)
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    true
}

fn decode_dib_row_bitfields32(
    src_row: &[u8],
    dst_row: &mut [u8],
    (r_mask, g_mask, b_mask, a_mask): (u32, u32, u32, u32),
) -> bool {
    let mut nonzero_alpha = false;
    for (src, dst) in src_row
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_row.as_chunks_mut::<4>().0)
    {
        let pixel = u32::from_le_bytes(*src);
        let a = if a_mask == 0 {
            255
        } else {
            extract_masked_channel(pixel, a_mask)
        };
        if a != 0 {
            nonzero_alpha = true;
        }
        dst[0] = extract_masked_channel(pixel, r_mask);
        dst[1] = extract_masked_channel(pixel, g_mask);
        dst[2] = extract_masked_channel(pixel, b_mask);
        dst[3] = a;
    }
    nonzero_alpha
}

fn decode_dib_row_bgra32(src_row: &[u8], dst_row: &mut [u8]) -> bool {
    let mut nonzero_alpha = false;
    for (src, dst) in src_row
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_row.as_chunks_mut::<4>().0)
    {
        let a = src[3];
        if a != 0 {
            nonzero_alpha = true;
        }
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = a;
    }
    nonzero_alpha
}

/// Converts a Win32 `CF_DIB` or `CF_DIBV5` buffer (24bpp or 32bpp, bottom-up or top-down,
/// `BI_RGB` or 32bpp `BI_BITFIELDS`) into a top-down straight-alpha [`RgbaImage`].
pub(crate) fn dib_to_rgba(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    let header = parse_dib_header(bytes)?;
    let width_usize = usize::try_from(header.width).map_err(|_| PlatformError::InvalidImageData)?;
    let height_usize =
        usize::try_from(header.height).map_err(|_| PlatformError::InvalidImageData)?;

    let required_pixel_bytes = header
        .stride
        .checked_mul(height_usize)
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_end = header
        .pixel_offset
        .checked_add(required_pixel_bytes)
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_data = bytes
        .get(header.pixel_offset..pixel_end)
        .ok_or(PlatformError::InvalidImageData)?;

    let mut rgba = vec![0u8; header.rgba_byte_len];
    let mut any_nonzero_alpha = false;

    for (dst_y, dst_row) in rgba.chunks_exact_mut(width_usize * 4).enumerate() {
        let src_y = if header.top_down {
            dst_y
        } else {
            height_usize - 1 - dst_y
        };
        let src_row = &pixel_data[src_y * header.stride..(src_y + 1) * header.stride];

        any_nonzero_alpha |= if header.bit_count == 24 {
            decode_dib_row_bgr24(src_row, dst_row)
        } else if let Some(masks) = header.bitfields_masks {
            decode_dib_row_bitfields32(src_row, dst_row, masks)
        } else {
            decode_dib_row_bgra32(src_row, dst_row)
        };
    }

    // Many Windows apps write 32bpp BGRX with zeroed alpha byte; promote fully zero alpha to opaque.
    if !any_nonzero_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    RgbaImage::new(header.width, header.height, rgba).map_err(|_| PlatformError::InvalidImageData)
}
