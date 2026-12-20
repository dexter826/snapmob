use std::{fs, path::Path};

use anyhow::{Context as _, Result, bail};

const REQUIRED_ICO_SIZES: [u16; 5] = [16, 24, 32, 48, 256];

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
    for idx in 0..count {
        let base = 6 + idx * 16;
        let width = match bytes[base] {
            0 => 256,
            other => u16::from(other),
        };
        let height = match bytes[base + 1] {
            0 => 256,
            other => u16::from(other),
        };
        let payload_len = usize::try_from(u32::from_le_bytes([
            bytes[base + 8],
            bytes[base + 9],
            bytes[base + 10],
            bytes[base + 11],
        ]))
        .context("ICO entry length overflow")?;
        let payload_offset = usize::try_from(u32::from_le_bytes([
            bytes[base + 12],
            bytes[base + 13],
            bytes[base + 14],
            bytes[base + 15],
        ]))
        .context("ICO entry offset overflow")?;

        if payload_len == 0
            || payload_offset
                .checked_add(payload_len)
                .is_none_or(|end| end > bytes.len())
        {
            bail!(
                "ICO entry {idx} ({width}x{height}) has invalid payload range \
                 offset={payload_offset}, len={payload_len}, total={}",
                bytes.len()
            );
        }

        resolutions.push((width, height));
    }

    Ok(resolutions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ICON_RELATIVE_PATH, workspace_root};

    #[test]
    fn test_raymob_ico_contains_all_required_resolutions() {
        let root = workspace_root().expect("workspace root");
        let ico_bytes = fs::read(root.join(ICON_RELATIVE_PATH)).expect("read raymob.ico");
        let resolutions = parse_ico_resolutions(&ico_bytes).expect("parse ICO directory");
        for required in REQUIRED_ICO_SIZES {
            assert!(
                resolutions.contains(&(required, required)),
                "missing {required}x{required} in raymob.ico; found {resolutions:?}"
            );
        }
    }
}
