use std::{fs, path::Path};

use anyhow::{Context as _, Result, bail};

const REQUIRED_ICO_SIZES: [u16; 5] = [16, 24, 32, 48, 256];
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MIN_PNG_IHDR_LEN: usize = 8 + 4 + 4 + 13 + 4;
const MIN_BMP_INFO_HEADER_LEN: usize = 40;

pub(crate) fn validate_ico_file(icon_path: &Path) -> Result<()> {
    let bytes = fs::read(icon_path)
        .with_context(|| format!("could not read icon at {}", icon_path.display()))?;
    let resolutions = parse_ico_resolutions(&bytes)
        .with_context(|| format!("invalid ICO file at {}", icon_path.display()))?;
    for required in REQUIRED_ICO_SIZES {
        if !resolutions.contains(&(required, required)) {
            bail!(
                "{} is missing required {required}x{required} resolution (found: {resolutions:?})",
                icon_path.display()
            );
        }
    }
    Ok(())
}

fn parse_ico_resolutions(bytes: &[u8]) -> Result<Vec<(u16, u16)>> {
    if bytes.len() < 6 {
        bail!("ICO file is shorter than 6-byte header");
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let image_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if reserved != 0 || image_type != 1 || count == 0 {
        bail!("invalid ICO header (reserved={reserved}, type={image_type}, count={count})");
    }

    let dir_end = 6 + count * 16;
    if bytes.len() < dir_end {
        bail!(
            "ICO directory truncated: need {dir_end} bytes, got {}",
            bytes.len()
        );
    }

    let mut resolutions = Vec::with_capacity(count);
    for (idx, entry) in bytes[6..dir_end].as_chunks::<16>().0.iter().enumerate() {
        let width = match entry[0] {
            0 => 256,
            other => u16::from(other),
        };
        let height = match entry[1] {
            0 => 256,
            other => u16::from(other),
        };
        let payload_len = usize::try_from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]))
        .context("ICO entry length overflow")?;
        let payload_offset = usize::try_from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]))
        .context("ICO entry offset overflow")?;

        if payload_offset < dir_end {
            bail!(
                "ICO entry {idx} ({width}x{height}) payload offset {payload_offset} overlaps \
                 ICO header/directory (ends at {dir_end})"
            );
        }
        let Some(payload_end) = payload_offset.checked_add(payload_len) else {
            bail!(
                "ICO entry {idx} ({width}x{height}) payload range overflows \
                 (offset={payload_offset}, len={payload_len})"
            );
        };
        if payload_len == 0 || payload_end > bytes.len() {
            bail!(
                "ICO entry {idx} ({width}x{height}) has invalid payload range \
                 offset={payload_offset}, len={payload_len}, total={}",
                bytes.len()
            );
        }

        validate_ico_payload(&bytes[payload_offset..payload_end], idx, width, height)?;
        resolutions.push((width, height));
    }

    Ok(resolutions)
}

fn validate_ico_payload(payload: &[u8], idx: usize, width: u16, height: u16) -> Result<()> {
    if payload.starts_with(&PNG_SIGNATURE) {
        if payload.len() < MIN_PNG_IHDR_LEN {
            bail!(
                "ICO entry {idx} ({width}x{height}) PNG payload is truncated ({} bytes)",
                payload.len()
            );
        }
        let ihdr_len = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
        if ihdr_len != 13 || &payload[12..16] != b"IHDR" {
            bail!(
                "ICO entry {idx} ({width}x{height}) PNG payload is missing a valid 13-byte IHDR chunk"
            );
        }
        return Ok(());
    }

    if payload.len() < MIN_BMP_INFO_HEADER_LEN {
        bail!(
            "ICO entry {idx} ({width}x{height}) payload is neither PNG nor a valid \
             40-byte BITMAPINFOHEADER ({} bytes)",
            payload.len()
        );
    }
    let header_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let valid_header = usize::try_from(header_size)
        .is_ok_and(|size| size >= MIN_BMP_INFO_HEADER_LEN && size <= payload.len());
    if !valid_header {
        bail!(
            "ICO entry {idx} ({width}x{height}) BMP BITMAPINFOHEADER has invalid biSize={header_size} \
             (payload len={})",
            payload.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ICON_RELATIVE_PATH, workspace_root};

    fn minimal_png_payload(width: u32, height: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity(MIN_PNG_IHDR_LEN);
        buf.extend_from_slice(&PNG_SIGNATURE);
        buf.extend_from_slice(&13u32.to_be_bytes());
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, RGBA, compression, filter, interlace
        buf.extend_from_slice(&[0; 4]); // placeholder CRC
        buf
    }

    fn minimal_bmp_payload(header_size: u32, total_len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; total_len];
        buf[0..4].copy_from_slice(&header_size.to_le_bytes());
        buf
    }

    fn build_single_entry_ico(width_byte: u8, height_byte: u8, payload: &[u8]) -> Vec<u8> {
        let offset = 22u32;
        let len = u32::try_from(payload.len()).expect("payload fits in u32");
        let mut bytes = Vec::with_capacity(22 + payload.len());
        bytes.extend_from_slice(&0u16.to_le_bytes()); // reserved
        bytes.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
        bytes.extend_from_slice(&1u16.to_le_bytes()); // count = 1
        bytes.push(width_byte);
        bytes.push(height_byte);
        bytes.extend_from_slice(&[0, 0, 1, 0, 32, 0]);
        bytes.extend_from_slice(&len.to_le_bytes());
        bytes.extend_from_slice(&offset.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn test_snapmob_ico_contains_all_required_resolutions() {
        let root = workspace_root().expect("workspace root");
        validate_ico_file(&root.join(ICON_RELATIVE_PATH)).expect("repo snapmob.ico must be valid");
    }

    #[test]
    fn test_ico_decodes_zero_as_256_and_accepts_bmp_payload() {
        let png_ico = build_single_entry_ico(0, 0, &minimal_png_payload(256, 256));
        assert_eq!(
            parse_ico_resolutions(&png_ico).expect("parse 256x256 PNG ICO"),
            vec![(256, 256)]
        );

        let bmp_ico = build_single_entry_ico(32, 32, &minimal_bmp_payload(40, 48));
        assert_eq!(
            parse_ico_resolutions(&bmp_ico).expect("parse 32x32 BMP ICO"),
            vec![(32, 32)]
        );
    }

    #[test]
    fn test_ico_rejects_bad_headers_ranges_and_corrupt_payloads() {
        // Truncated header.
        assert!(parse_ico_resolutions(&[0, 0, 1, 0]).is_err());

        // Bad reserved, type, count.
        assert!(parse_ico_resolutions(&[1, 0, 1, 0, 1, 0]).is_err());
        assert!(parse_ico_resolutions(&[0, 0, 2, 0, 1, 0]).is_err());
        assert!(parse_ico_resolutions(&[0, 0, 1, 0, 0, 0]).is_err());

        // Truncated directory (claims 2 entries, only 1 present).
        let mut truncated_dir = build_single_entry_ico(16, 16, &minimal_png_payload(16, 16));
        truncated_dir[4..6].copy_from_slice(&2u16.to_le_bytes());
        truncated_dir.truncate(22);
        assert!(parse_ico_resolutions(&truncated_dir).is_err());

        // Overlapping directory payload (offset < dir_end).
        let mut overlapping = build_single_entry_ico(16, 16, &minimal_png_payload(16, 16));
        overlapping[18..22].copy_from_slice(&10u32.to_le_bytes());
        assert!(parse_ico_resolutions(&overlapping).is_err());

        // Out-of-bounds payload length and zero-length payload.
        let mut oob = build_single_entry_ico(16, 16, &minimal_png_payload(16, 16));
        oob[14..18].copy_from_slice(&999u32.to_le_bytes());
        assert!(parse_ico_resolutions(&oob).is_err());

        let mut zero_len = build_single_entry_ico(16, 16, &minimal_png_payload(16, 16));
        zero_len[14..18].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse_ico_resolutions(&zero_len).is_err());

        // Corrupt PNG payload (signature without full 13-byte IHDR).
        let mut bad_png = PNG_SIGNATURE.to_vec();
        bad_png.extend_from_slice(&12u32.to_be_bytes());
        bad_png.extend_from_slice(b"IHDR");
        bad_png.extend_from_slice(&[0; 20]);
        assert!(parse_ico_resolutions(&build_single_entry_ico(16, 16, &bad_png)).is_err());

        // Corrupt BMP payload (too short, header_size < 40, header_size > payload len).
        assert!(parse_ico_resolutions(&build_single_entry_ico(16, 16, &[0u8; 39])).is_err());
        assert!(
            parse_ico_resolutions(&build_single_entry_ico(
                16,
                16,
                &minimal_bmp_payload(12, 40)
            ))
            .is_err()
        );
        assert!(
            parse_ico_resolutions(&build_single_entry_ico(
                16,
                16,
                &minimal_bmp_payload(108, 40)
            ))
            .is_err()
        );
    }

    #[test]
    fn test_validate_ico_file_rejects_missing_required_sizes() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let path = temp.path().join("partial.ico");
        fs::write(
            &path,
            build_single_entry_ico(16, 16, &minimal_png_payload(16, 16)),
        )
        .expect("write partial ICO");
        assert!(
            validate_ico_file(&path).is_err(),
            "ICO missing required sizes must fail validation"
        );
    }
}
