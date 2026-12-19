use super::{ClassifiedClip, ClipboardSnapshot, ColorValue, EmailAddress, HttpUrl};

#[must_use]
pub fn classify_snapshot(snapshot: &ClipboardSnapshot) -> Option<ClassifiedClip> {
    if snapshot.has_hdrop {
        let paths: Vec<_> = snapshot
            .hdrop_paths
            .iter()
            .filter(|path| {
                let bytes = path.as_os_str().as_encoded_bytes();
                !bytes.is_empty() && !bytes.contains(&0)
            })
            .cloned()
            .collect();
        if !paths.is_empty() {
            return Some(ClassifiedClip::File { paths });
        }
    }

    let text = snapshot
        .unicode_text
        .as_deref()
        .filter(|_| snapshot.has_unicode_text);
    if snapshot.has_unicode_text && snapshot.has_office_or_rich_text_formats {
        return text.and_then(classify_text);
    }
    for (advertised, image) in [
        (snapshot.has_png, &snapshot.png),
        (snapshot.has_dib, &snapshot.dib),
    ] {
        if advertised {
            if let Some(image) = image {
                return Some(ClassifiedClip::Image(image.clone()));
            }
        }
    }
    text.and_then(classify_text)
}

fn classify_text(text: &str) -> Option<ClassifiedClip> {
    if text.trim().is_empty() {
        return None;
    }
    // Parsers inspect trimmed views; every variant holds the original UTF-8 for paste and dedup.
    if let Ok(color) = ColorValue::parse(text) {
        return Some(ClassifiedClip::Color(color));
    }
    if let Ok(url) = HttpUrl::parse(text) {
        return Some(ClassifiedClip::Link { url });
    }
    if let Ok(address) = EmailAddress::parse(text) {
        return Some(ClassifiedClip::Email { address });
    }
    Some(ClassifiedClip::Text {
        text: text.to_owned(),
        char_count: text.chars().count(),
        word_count: text.split_whitespace().count(),
    })
}

#[cfg(test)]
mod tests {
    use crate::domain::{
        ClassifiedClip, ClipboardSnapshot, ContentType, RgbaImage, classify_snapshot,
    };
    use std::path::PathBuf;

    fn text_snapshot(text: &str) -> ClipboardSnapshot {
        ClipboardSnapshot {
            has_unicode_text: true,
            unicode_text: Some(text.to_owned()),
            ..ClipboardSnapshot::default()
        }
    }

    #[test]
    fn test_color_parsing_hex_rgb_hsl() {
        for (input, expected) in [
            ("#fff", [255, 255, 255, 255]),
            ("#f018", [255, 0, 17, 136]),
            ("#1e1e2e", [30, 30, 46, 255]),
            ("#1e1e2ecc", [30, 30, 46, 204]),
            ("rgb(255, 0, 128)", [255, 0, 128, 255]),
            ("rgba(10, 20, 30, 0.5)", [10, 20, 30, 128]),
            ("hsl(120, 100%, 50%)", [0, 255, 0, 255]),
            ("  HSLA(0.5turn 100% 50% / 25%) \t", [0, 255, 255, 64]),
            ("rgb(100% 50% 0% / 1)", [255, 128, 0, 255]),
            (" \tRGB(none\t50% 255 / NoNe) ", [0, 128, 255, 0]),
            ("hsl(none 100% 50% / none)", [255, 0, 0, 0]),
            ("hsla(120 none 50%)", [128, 128, 128, 255]),
            ("hsl(120 100% none)", [0, 0, 0, 255]),
        ] {
            let Some(ClassifiedClip::Color(color)) = classify_snapshot(&text_snapshot(input))
            else {
                panic!("expected a color for {input}");
            };
            assert_eq!(color.rgba(), expected, "{input}");
            assert_eq!(color.raw(), input);
        }
        for input in [
            "#12345",
            "rgb(300, 0, 0)",
            "rgba(0, 0, 0, NaN)",
            "rgb(1_0, 0, 0)",
            "rgb(1., 0, 0)",
            "rgb(10%, 20, 30%)",
            "hsl(0 100% 110%)",
            "rgb(0 0 0 0.5)",
            "rgb(none, 0, 0)",
            "rgba(0, 0, 0, none)",
            "hsl(0, none, 50%)",
            "rgb(none% 0 0)",
        ] {
            assert_eq!(
                classify_snapshot(&text_snapshot(input)).map(|clip| clip.content_type()),
                Some(ContentType::Text),
                "{input}",
            );
        }
    }

    #[test]
    fn color_functions_reject_non_css_delimiters_and_line_breaks() {
        for input in [
            "rgb(1,\u{00a0}2,3)",
            "rgb(1,\u{000b}2,3)",
            "rgb(1\u{2003}2 3)",
            "rgb(1 2 3 /\u{00a0}0.5)",
            "hsl(120\n100% 50%)",
        ] {
            assert_eq!(
                classify_snapshot(&text_snapshot(input)).map(|clip| clip.content_type()),
                Some(ContentType::Text),
                "{input:?}",
            );
        }
    }

    #[test]
    fn test_link_and_email_classification() {
        for (input, expected) in [
            ("https://docs.rs/gpui", Some(ContentType::Link)),
            ("dev@example.com", Some(ContentType::Email)),
            (" \tHTTPS://EXAMPLE.com/Đ?q=A ", Some(ContentType::Link)),
            (" \tDev+tag@Example.com ", Some(ContentType::Email)),
            ("http://example.com/a path", Some(ContentType::Text)),
            ("dev @example.com", Some(ContentType::Text)),
            ("http:///example.com", Some(ContentType::Text)),
            ("https://example.com\nmore", Some(ContentType::Text)),
            ("", None),
            ("\r\n  \t", None),
        ] {
            assert_eq!(
                classify_snapshot(&text_snapshot(input)).map(|clip| clip.content_type()),
                expected,
                "{input:?}",
            );
        }
        let input = " \tHTTPS://EXAMPLE.com/Đ?q=A ";
        let Some(ClassifiedClip::Link { url }) = classify_snapshot(&text_snapshot(input)) else {
            panic!("expected a link");
        };
        assert_eq!(url.raw(), input);
        assert_eq!(url.as_str(), "HTTPS://EXAMPLE.com/Đ?q=A");
        let input = " \tDev+tag@Example.com ";
        let Some(ClassifiedClip::Email { address }) = classify_snapshot(&text_snapshot(input))
        else {
            panic!("expected an email address");
        };
        assert_eq!(address.raw(), input);
        assert_eq!(address.as_str(), "Dev+tag@Example.com");
    }

    #[test]
    fn test_excel_office_coexistence_prefers_text_over_dib() {
        let mut snapshot = ClipboardSnapshot {
            has_dib: true,
            dib: Some(RgbaImage::new(1, 1, vec![10, 20, 30, 255]).unwrap()),
            has_office_or_rich_text_formats: true,
            has_unicode_text: true,
            unicode_text: Some("A1\tB1\r\nA2\tB2".to_owned()),
            ..ClipboardSnapshot::default()
        };
        assert_eq!(
            classify_snapshot(&snapshot).map(|clip| clip.content_type()),
            Some(ContentType::Text),
        );
        snapshot.has_png = true;
        snapshot.png = Some(RgbaImage::new(1, 1, vec![20, 30, 40, 255]).unwrap());
        snapshot.unicode_text = Some(" \r\n\t ".to_owned());
        assert!(classify_snapshot(&snapshot).is_none());
        snapshot.unicode_text = None;
        assert!(classify_snapshot(&snapshot).is_none());
        snapshot.has_unicode_text = false;
        assert_eq!(
            classify_snapshot(&snapshot),
            snapshot.png.clone().map(ClassifiedClip::Image)
        );
    }

    #[test]
    fn test_browser_explicit_png_classifies_as_image() {
        let png = RgbaImage::new(1, 1, vec![1, 2, 3, 4]).unwrap();
        let mut snapshot = ClipboardSnapshot {
            has_png: true,
            png: Some(png.clone()),
            has_dib: true,
            dib: Some(RgbaImage::new(1, 1, vec![5, 6, 7, 8]).unwrap()),
            ..ClipboardSnapshot::default()
        };
        assert_eq!(
            classify_snapshot(&snapshot),
            Some(ClassifiedClip::Image(png.clone()))
        );
        snapshot.has_unicode_text = true;
        snapshot.unicode_text = Some("https://example.com".to_owned());
        assert_eq!(
            classify_snapshot(&snapshot),
            Some(ClassifiedClip::Image(png))
        );
        assert!(RgbaImage::new(1, 1, vec![1, 2, 3]).is_err());
        snapshot.png = RgbaImage::new(1, 1, vec![1, 2, 3]).ok();
        assert_eq!(
            classify_snapshot(&snapshot),
            snapshot.dib.clone().map(ClassifiedClip::Image)
        );
        snapshot.has_dib = false;
        assert_eq!(
            classify_snapshot(&snapshot).map(|clip| clip.content_type()),
            Some(ContentType::Link),
        );
        snapshot.has_unicode_text = false;
        assert!(classify_snapshot(&snapshot).is_none());
    }

    #[test]
    fn test_hdrop_prefers_nonempty_file_list_and_preserves_order() {
        let paths = ["third.txt", "first.txt", "second.txt"].map(PathBuf::from);
        let mut hdrop_paths = paths.to_vec();
        hdrop_paths.insert(1, PathBuf::new());
        hdrop_paths.insert(2, PathBuf::from("invalid\0path"));
        let snapshot = ClipboardSnapshot {
            has_hdrop: true,
            hdrop_paths,
            has_png: true,
            png: Some(RgbaImage::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
            has_office_or_rich_text_formats: true,
            ..text_snapshot("Excel")
        };
        assert_eq!(
            classify_snapshot(&snapshot),
            Some(ClassifiedClip::File {
                paths: paths.to_vec()
            })
        );
    }

    #[test]
    fn test_oversized_text_counts_accurately_and_empty_paths_skipped() {
        let text = "Đ  ".repeat(512 * 1024);
        let mut snapshot = ClipboardSnapshot {
            has_hdrop: true,
            hdrop_paths: vec![PathBuf::new(), PathBuf::from("invalid\0path")],
            ..text_snapshot(&text)
        };
        let Some(ClassifiedClip::Text {
            text: captured,
            char_count,
            word_count,
        }) = classify_snapshot(&snapshot)
        else {
            panic!("expected text when all file paths are invalid");
        };
        assert_eq!(captured, text);
        assert_eq!(char_count, 3 * 512 * 1024);
        assert_eq!(word_count, 512 * 1024);
        snapshot.has_unicode_text = false;
        assert!(classify_snapshot(&snapshot).is_none());
    }

    #[test]
    fn rejects_empty_or_unrepresentable_rgba_dimensions() {
        assert!(RgbaImage::new(0, 1, vec![]).is_err());
        assert!(RgbaImage::new(u32::MAX, u32::MAX, vec![]).is_err());
    }
}
