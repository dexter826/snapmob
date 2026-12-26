use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use crate::fs_util::SNAPMOB_TMP_PREFIX;

/// Evict oldest `.enc` entries in `dir` to stay within `max_files` and `max_bytes`,
/// preserving `keep_stem`, while also sweeping stale `.snapmob-tmp-*` crash remnants.
///
/// Must be called under an exclusive directory write guard.
pub(crate) fn prune_enc_dir(
    dir: &Path,
    max_files: usize,
    max_bytes: u64,
    keep_stem: &str,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    let mut total_count = 0usize;
    let mut total_bytes = 0u64;
    let mut candidates: Vec<(SystemTime, String, PathBuf, u64)> = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(error = %error, "failed to read cache directory entry during prune");
                continue;
            }
        };
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let is_file = match entry.file_type() {
            Ok(ft) => ft.is_file(),
            Err(error) => {
                tracing::warn!(error = %error, "failed to inspect cache entry type during prune");
                continue;
            }
        };
        if !is_file {
            continue;
        }
        if name_str.starts_with(SNAPMOB_TMP_PREFIX) {
            if let Err(error) = fs::remove_file(entry.path())
                && error.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(error = %error, "failed to remove stale temp file during cache prune");
            }
            continue;
        }
        let Some(stem) = name_str.strip_suffix(".enc") else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let len = meta.len();
        total_count += 1;
        total_bytes = total_bytes.saturating_add(len);
        if stem != keep_stem {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((mtime, stem.to_owned(), entry.path(), len));
        }
    }

    if total_count <= max_files && total_bytes <= max_bytes {
        return Ok(());
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, _, path, len) in candidates {
        if total_count <= max_files && total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                total_count = total_count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                total_count = total_count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(error) => {
                tracing::warn!(error = %error, "failed to evict cache entry during prune");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::prune_enc_dir;
    use crate::fs_util::SNAPMOB_TMP_PREFIX;

    #[test]
    fn prune_enc_dir_enforces_count_and_byte_budgets_and_sweeps_tmp_files() {
        let root = TempDir::new().expect("temp dir");
        let dir = root.path().join("cache");
        fs::create_dir_all(&dir).expect("create dir");
        for i in 0..5 {
            fs::write(dir.join(format!("item{i}.enc")), vec![0u8; 100]).expect("write enc");
        }
        let stale_tmp = dir.join(format!("{SNAPMOB_TMP_PREFIX}orphan"));
        let keep_other = dir.join("unrelated.txt");
        fs::write(&stale_tmp, b"partial").expect("write tmp");
        fs::write(&keep_other, b"keep").expect("write unrelated");

        prune_enc_dir(&dir, 10, 250, "item0").expect("prune by bytes");
        assert!(!stale_tmp.exists(), "stale temp file must be swept");
        assert!(keep_other.exists(), "unrelated files must remain untouched");
        let remaining: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".enc"))
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(dir.join("item0.enc").exists());

        // Enforce file count limit below current count while keeping item0.
        prune_enc_dir(&dir, 1, 10_000, "item0").expect("prune by count");
        let remaining_after: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".enc"))
            .collect();
        assert_eq!(remaining_after.len(), 1);
        assert!(dir.join("item0.enc").exists());
    }
}
