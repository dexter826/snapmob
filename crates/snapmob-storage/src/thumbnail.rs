use snapmob_core::domain::RgbaImage;

use crate::{
    StorageError,
    image_codec::{MAX_IMAGE_SIDE, MAX_PIXELS_BYTES, rgba_size},
};

/// Center-crop to the largest square and resize to `side x side` RGBA8 pixels.
///
/// # Errors
/// Returns [`StorageError::InvalidImage`] if `side` is zero or exceeds `MAX_IMAGE_SIDE`,
/// [`StorageError::ImageExceedsLimit`] if the RGBA output buffer exceeds `MAX_PIXELS_BYTES`,
/// or an allocation error if the output buffer cannot be reserved.
pub fn build_cover_thumbnail(image: &RgbaImage, side: u32) -> Result<RgbaImage, StorageError> {
    if side == 0 || side > MAX_IMAGE_SIDE {
        return Err(StorageError::InvalidImage);
    }
    let out_bytes = rgba_size(side, side, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES)?;
    let src_w = image.width();
    let src_h = image.height();
    let crop = src_w.min(src_h);
    if crop == side && src_w == side && src_h == side {
        return Ok(image.clone());
    }
    let crop_x = (src_w - crop) / 2;
    let crop_y = (src_h - crop) / 2;

    let mut out = Vec::new();
    out.try_reserve_exact(out_bytes)?;

    let src = image.rgba();
    if crop == 1 {
        let px = pixel_at(src, src_w, crop_x, crop_y);
        for _ in 0..(u64::from(side) * u64::from(side)) {
            out.extend_from_slice(&px);
        }
    } else if crop >= side {
        downscale_area(src, src_w, crop_x, crop_y, crop, side, &mut out);
    } else {
        upscale_bilinear(src, src_w, crop_x, crop_y, crop, side, &mut out);
    }

    Ok(RgbaImage::new(side, side, out)?)
}

fn pixel_at(src: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = (y as usize * width as usize + x as usize) * 4;
    [src[idx], src[idx + 1], src[idx + 2], src[idx + 3]]
}

fn downscale_area(
    src: &[u8],
    src_w: u32,
    crop_x: u32,
    crop_y: u32,
    crop: u32,
    side: u32,
    out: &mut Vec<u8>,
) {
    let crop_u64 = u64::from(crop);
    let side_u64 = u64::from(side);

    for dy in 0..side {
        let (y0, y1) = sample_span(dy, crop_u64, side_u64);
        for dx in 0..side {
            let (x0, x1) = sample_span(dx, crop_u64, side_u64);
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = (crop_y + sy) as usize * src_w as usize;
                for sx in x0..x1 {
                    let idx = (row + (crop_x + sx) as usize) * 4;
                    let alpha = u64::from(src[idx + 3]);
                    sum_a += alpha;
                    sum_r += u64::from(src[idx]) * alpha;
                    sum_g += u64::from(src[idx + 1]) * alpha;
                    sum_b += u64::from(src[idx + 2]) * alpha;
                    count += 1;
                }
            }
            out.extend_from_slice(&finalize_area_pixel(sum_r, sum_g, sum_b, sum_a, count));
        }
    }
}

fn sample_span(dest: u32, crop: u64, side: u64) -> (u32, u32) {
    let start = u64::from(dest) * crop / side;
    let end = (u64::from(dest + 1) * crop)
        .div_ceil(side)
        .min(crop)
        .max(start + 1);
    #[allow(
        clippy::cast_possible_truncation,
        reason = "start and end are bounded by crop: u32"
    )]
    (start as u32, end as u32)
}

fn finalize_area_pixel(sum_r: u64, sum_g: u64, sum_b: u64, sum_a: u64, count: u64) -> [u8; 4] {
    if sum_a == 0 || count == 0 {
        return [0, 0, 0, 0];
    }
    let avg_channel = |weighted: u64| -> u8 {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "weighted / sum_a is bounded by 255"
        )]
        let value = ((weighted + sum_a / 2) / sum_a).min(255) as u8;
        value
    };
    #[allow(
        clippy::cast_possible_truncation,
        reason = "sum_a / count is bounded by 255"
    )]
    let out_a = ((sum_a + count / 2) / count).min(255) as u8;
    [
        avg_channel(sum_r),
        avg_channel(sum_g),
        avg_channel(sum_b),
        out_a,
    ]
}

fn upscale_bilinear(
    src: &[u8],
    src_w: u32,
    crop_x: u32,
    crop_y: u32,
    crop: u32,
    side: u32,
    out: &mut Vec<u8>,
) {
    let max_coord = crop - 1;
    let max_f = f64::from(max_coord);
    let scale = f64::from(crop) / f64::from(side);

    for dy in 0..side {
        let fy = ((f64::from(dy) + 0.5) * scale - 0.5).clamp(0.0, max_f);
        let (y0, y1, ty) = interp_coords(fy, max_coord);
        for dx in 0..side {
            let fx = ((f64::from(dx) + 0.5) * scale - 0.5).clamp(0.0, max_f);
            let (x0, x1, tx) = interp_coords(fx, max_coord);
            let samples = [
                (
                    (1.0 - tx) * (1.0 - ty),
                    pixel_at(src, src_w, crop_x + x0, crop_y + y0),
                ),
                (
                    tx * (1.0 - ty),
                    pixel_at(src, src_w, crop_x + x1, crop_y + y0),
                ),
                (
                    (1.0 - tx) * ty,
                    pixel_at(src, src_w, crop_x + x0, crop_y + y1),
                ),
                (tx * ty, pixel_at(src, src_w, crop_x + x1, crop_y + y1)),
            ];
            out.extend_from_slice(&blend_samples(samples));
        }
    }
}

fn interp_coords(coord: f64, max_coord: u32) -> (u32, u32, f64) {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "coord is clamped to 0.0..=max_coord"
    )]
    let lo = coord.floor() as u32;
    let hi = (lo + 1).min(max_coord);
    (lo, hi, coord - f64::from(lo))
}

fn blend_samples(samples: [(f64, [u8; 4]); 4]) -> [u8; 4] {
    let mut sum_r = 0.0;
    let mut sum_g = 0.0;
    let mut sum_b = 0.0;
    let mut sum_a = 0.0;
    for (weight, px) in samples {
        let a = f64::from(px[3]);
        let wa = weight * a;
        sum_a += wa;
        sum_r += f64::from(px[0]) * wa;
        sum_g += f64::from(px[1]) * wa;
        sum_b += f64::from(px[2]) * wa;
    }
    if sum_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    [
        clamp_u8(sum_r / sum_a),
        clamp_u8(sum_g / sum_a),
        clamp_u8(sum_b / sum_a),
        clamp_u8(sum_a),
    ]
}

fn clamp_u8(value: f64) -> u8 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "value is rounded and clamped into 0.0..=255.0"
    )]
    let byte = value.round().clamp(0.0, 255.0) as u8;
    byte
}

#[cfg(test)]
mod tests {
    use snapmob_core::domain::RgbaImage;

    use super::build_cover_thumbnail;

    #[test]
    fn portrait_crop_extracts_vertical_center_square() {
        // 100x200 portrait: top/bottom 50px bands are red, center 100x100 square is green.
        let mut portrait = Vec::with_capacity(100 * 200 * 4);
        for y in 0..200 {
            let px = if (50..150).contains(&y) {
                [0, 200, 0, 255]
            } else {
                [200, 0, 0, 255]
            };
            for _x in 0..100 {
                portrait.extend_from_slice(&px);
            }
        }
        let thumb = build_cover_thumbnail(&RgbaImage::new(100, 200, portrait).expect("rgba"), 48)
            .expect("portrait thumb");
        assert_eq!((thumb.width(), thumb.height()), (48, 48));
        assert!(
            thumb
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [0, 200, 0, 255])
        );
    }

    #[test]
    fn premultiplied_alpha_blending_prevents_zero_alpha_color_bleed() {
        // 4x4 checkerboard: transparent red [255, 0, 0, 0] mixed with semi-transparent teal [0, 200, 100, 128].
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                if (x + y) % 2 == 0 {
                    pixels.extend_from_slice(&[255, 0, 0, 0]);
                } else {
                    pixels.extend_from_slice(&[0, 200, 100, 128]);
                }
            }
        }
        let img = RgbaImage::new(4, 4, pixels).expect("4x4");

        // Downscale 4x4 -> 2x2 (area filter): zero-alpha red must NOT bleed into RGB!
        let down = build_cover_thumbnail(&img, 2).expect("downscale");
        for px in down.rgba().as_chunks::<4>().0 {
            assert_eq!(*px, [0, 200, 100, 64]);
        }

        // Upscale 4x4 -> 16x16 (bilinear filter): zero-alpha red must NOT bleed into RGB!
        let up = build_cover_thumbnail(&img, 16).expect("upscale");
        for px in up.rgba().as_chunks::<4>().0 {
            assert_eq!(px[0], 0, "zero-alpha red must not bleed into upscaled RGB");
            if px[3] > 0 {
                assert_eq!(px[1], 200);
                assert_eq!(px[2], 100);
            } else {
                assert_eq!(*px, [0, 0, 0, 0]);
            }
        }

        // Fully transparent image produces all zero bytes in both downscale and upscale paths.
        let clear = RgbaImage::new(4, 4, [255, 128, 64, 0].repeat(16)).expect("clear");
        assert!(
            build_cover_thumbnail(&clear, 2)
                .expect("down clear")
                .rgba()
                .iter()
                .all(|&b| b == 0)
        );
        assert!(
            build_cover_thumbnail(&clear, 16)
                .expect("up clear")
                .rgba()
                .iter()
                .all(|&b| b == 0)
        );
    }

    #[test]
    fn non_uniform_upscale_interpolates_corners_and_interior() {
        // 2x2 distinct corners: black, red, green, yellow.
        let src = RgbaImage::new(
            2,
            2,
            vec![
                0, 0, 0, 255, // (0, 0)
                200, 0, 0, 255, // (1, 0)
                0, 200, 0, 255, // (0, 1)
                200, 200, 0, 255, // (1, 1)
            ],
        )
        .expect("2x2");
        let up = build_cover_thumbnail(&src, 16).expect("upscale 2x2 to 16x16");
        let px = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 16 + x) * 4;
            [
                up.rgba()[idx],
                up.rgba()[idx + 1],
                up.rgba()[idx + 2],
                up.rgba()[idx + 3],
            ]
        };
        assert_eq!(px(0, 0), [0, 0, 0, 255]);
        assert_eq!(px(15, 0), [200, 0, 0, 255]);
        assert_eq!(px(0, 15), [0, 200, 0, 255]);
        assert_eq!(px(15, 15), [200, 200, 0, 255]);
        // Center pixels should be interpolated near (100, 100, 0, 255).
        let center = px(7, 7);
        assert!((80..=120).contains(&center[0]));
        assert!((80..=120).contains(&center[1]));
        assert_eq!(center[2], 0);
        assert_eq!(center[3], 255);
    }
}
