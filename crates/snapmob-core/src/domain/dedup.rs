use std::{
    ffi::OsStr,
    path::{Component, Path, Prefix},
};

use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::{ClassifiedClip, ContentHash};

#[must_use]
#[allow(clippy::missing_panics_doc, reason = "HMAC accepts keys of any length")]
pub fn compute_content_hash(hmac_key: &[u8; 32], payload: &ClassifiedClip) -> ContentHash {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(hmac_key).expect("HMAC accepts keys of any length");
    match payload {
        ClassifiedClip::Text { text, .. } => {
            mac.update(b"T");
            mac.update(text.as_bytes());
        }
        ClassifiedClip::Link { url } => {
            mac.update(b"L");
            mac.update(url.raw().as_bytes());
        }
        ClassifiedClip::Email { address } => {
            mac.update(b"E");
            mac.update(address.raw().as_bytes());
        }
        ClassifiedClip::Color(color) => {
            mac.update(b"C");
            mac.update(color.raw().as_bytes());
        }
        ClassifiedClip::Image(image) => {
            mac.update(b"I");
            mac.update(&image.width().to_le_bytes());
            mac.update(&image.height().to_le_bytes());
            mac.update(image.rgba());
        }
        ClassifiedClip::File { paths } => {
            mac.update(b"F");
            let mut keys: Vec<_> = paths.iter().map(|path| path_key(path)).collect();
            keys.sort_unstable();
            for key in keys {
                mac.update(&(key.len() as u64).to_le_bytes());
                mac.update(&key);
            }
        }
    }
    ContentHash::new(mac.finalize().into_bytes().into())
}

fn path_key(path: &Path) -> Vec<u8> {
    let mut key = Vec::new();
    // Verbatim/device paths do not share ordinary Windows separator and dot semantics.
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        if prefix.kind().is_verbatim() || matches!(prefix.kind(), Prefix::DeviceNS(_)) {
            key.push(b'V');
            path_field(&mut key, path.as_os_str());
            return key;
        }
    }
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::UNC(server, share) => {
                    key.push(b'U');
                    path_field(&mut key, server);
                    path_field(&mut key, share);
                }
                Prefix::Disk(letter) => {
                    let drive = format!("{}:", char::from(letter.to_ascii_uppercase()));
                    key.push(b'P');
                    path_field(&mut key, OsStr::new(&drive));
                }
                _ => {
                    key.push(b'P');
                    path_field(&mut key, prefix.as_os_str());
                }
            },
            Component::RootDir => key.push(b'R'),
            Component::CurDir if path == Path::new(".") => key.push(b'.'),
            Component::CurDir => {}
            Component::ParentDir => key.push(b'^'),
            Component::Normal(name) => {
                key.push(b'N');
                path_field(&mut key, name);
            }
        }
    }
    key
}

fn path_field(key: &mut Vec<u8>, value: &OsStr) {
    #[cfg(windows)]
    let bytes: Vec<_> = {
        use std::os::windows::ffi::OsStrExt;
        value.encode_wide().flat_map(u16::to_le_bytes).collect()
    };
    #[cfg(not(windows))]
    let bytes = value.as_encoded_bytes();

    key.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    key.extend(bytes);
}

#[cfg(test)]
mod tests {
    use crate::domain::{
        ClassifiedClip, ClipId, ClipItem, ClipPayload, ContentType, ExeName, HttpUrl, RgbaImage,
        SourceAppInfo, compute_content_hash,
    };
    use std::path::PathBuf;

    const KEY: [u8; 32] = [42; 32];

    fn files(paths: &[&str]) -> ClassifiedClip {
        ClassifiedClip::File {
            paths: paths.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn test_hmac_dedup_normalization_and_promotion() {
        let first = files(&["first/./item", "second"]);
        let reordered = files(&["./second", "first/item"]);
        assert_eq!(
            compute_content_hash(&KEY, &first),
            compute_content_hash(&KEY, &reordered)
        );
        let url = HttpUrl::parse("https://example.com").unwrap();
        let text = ClassifiedClip::Text {
            text: url.raw().to_owned(),
            char_count: 19,
            word_count: 1,
        };
        let hash = compute_content_hash(&KEY, &text);
        assert_ne!(
            hash,
            compute_content_hash(&KEY, &ClassifiedClip::Link { url })
        );
        assert_ne!(hash, compute_content_hash(&[43; 32], &text));

        let source = |name: &str| SourceAppInfo {
            exe_name: ExeName::parse(name).unwrap(),
            display_name: name.to_owned(),
            exe_path: None,
            icon_key: None,
        };
        let mut item = ClipItem {
            id: ClipId::new(7).unwrap(),
            content_hash: hash,
            content_type: ContentType::Text,
            payload: ClipPayload::Text {
                text: "https://example.com".to_owned(),
                char_count: 19,
                word_count: 1,
            },
            source_app: source("first.exe"),
            is_pinned: true,
            times_copied: 1,
            first_copied_at: 10,
            last_copied_at: 10,
        };
        let original = item.clone();
        item.promote_duplicate(source("second.exe"), 20);
        assert_eq!(item.times_copied, 2);
        assert_eq!(item.last_copied_at, 20);
        assert_eq!(item.source_app, source("second.exe"));
        assert_eq!(item.first_copied_at, 10);
        assert!(item.is_pinned);
        assert_eq!(item, original);
        assert_eq!(item.payload, original.payload);
        assert_eq!(item.content_hash, original.content_hash);
        item.times_copied = u32::MAX;
        item.promote_duplicate(source("third.exe"), 30);
        assert_eq!(item.times_copied, u32::MAX);
        assert_eq!(item.last_copied_at, 30);
    }

    #[test]
    fn hashes_original_text_including_case_and_padding() {
        let link = |input| ClassifiedClip::Link {
            url: HttpUrl::parse(input).unwrap(),
        };
        let hash = compute_content_hash(&KEY, &link("HTTPS://EXAMPLE.com/Đ"));
        for input in [
            " HTTPS://EXAMPLE.com/Đ ",
            "https://example.com/Đ",
            "HTTPS://EXAMPLE.com/D",
        ] {
            assert_ne!(hash, compute_content_hash(&KEY, &link(input)));
        }
    }

    #[test]
    fn hashes_file_boundaries_case_and_unresolved_parent_components() {
        for (a, b) in [
            (vec!["ab", "c"], vec!["a", "bc"]),
            (vec!["first", "first"], vec!["first"]),
            (vec!["Dir/first"], vec!["dir/first"]),
            (vec!["a/../b"], vec!["b"]),
        ] {
            assert_ne!(
                compute_content_hash(&KEY, &files(&a)),
                compute_content_hash(&KEY, &files(&b))
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn hashes_windows_paths_without_lossy_unicode_or_namespace_folding() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};

        assert_eq!(
            compute_content_hash(&KEY, &files(&[r"C:\dir\first", r"\\server\share\file"])),
            compute_content_hash(&KEY, &files(&["//server/share/file", "C:/dir/./first"])),
        );
        assert_ne!(
            compute_content_hash(&KEY, &files(&[r"\\?\C:\dir\first"])),
            compute_content_hash(&KEY, &files(&[r"\\?\C:\dir\.\first"])),
        );
        let invalid_unicode = ClassifiedClip::File {
            paths: vec![PathBuf::from(OsString::from_wide(&[0xd800]))],
        };
        assert_ne!(
            compute_content_hash(&KEY, &invalid_unicode),
            compute_content_hash(&KEY, &files(&["\u{fffd}"])),
        );
    }

    #[cfg(windows)]
    #[test]
    fn hashes_only_ordinary_windows_drive_letters_case_insensitively() {
        let hash = |path| compute_content_hash(&KEY, &files(&[path]));
        assert_eq!(hash(r"C:\Dir\first"), hash(r"c:\Dir\first"));
        assert_eq!(hash(r"C:Dir\first"), hash(r"c:Dir\first"));
        assert_ne!(hash(r"C:Dir\first"), hash(r"C:\Dir\first"));
        assert_ne!(hash(r"C:\Dir\first"), hash(r"D:\Dir\first"));
        assert_ne!(hash(r"C:\Dir\first"), hash(r"c:\dir\first"));
        assert_ne!(hash(r"\\?\C:\Dir\first"), hash(r"\\?\c:\Dir\first"));
        assert_ne!(hash(r"\\.\C:\Dir\first"), hash(r"\\.\c:\Dir\first"));
    }

    #[test]
    fn hash_includes_image_shape() {
        let rgba = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let wide = ClassifiedClip::Image(RgbaImage::new(2, 1, rgba.clone()).unwrap());
        let tall = ClassifiedClip::Image(RgbaImage::new(1, 2, rgba).unwrap());
        assert_ne!(
            compute_content_hash(&KEY, &wide),
            compute_content_hash(&KEY, &tall)
        );
    }
}
