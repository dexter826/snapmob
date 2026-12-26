use std::{borrow::Cow, sync::Arc};

use gpui::{AssetSource, Hsla, IntoElement, RenderImage, Result, SharedString, Styled, px, svg};
use image::ImageFormat;
use snapmob_core::domain::{ContentType, RgbaImage, TypeFilter};

use crate::render_image::rgba_to_render_image;

const BRAND_ICON_PNG: &[u8] = include_bytes!("../../../../assets/icons/tray_normal.png");

/// Typed monochrome SVG icons embedded directly into the binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiIcon {
    AllTypes,
    Text,
    Image,
    File,
    Link,
    Email,
    Color,
    Search,
    ChevronDown,
    Pin,
    Check,
    Paste,
    Copy,
    ExternalLink,
    Folder,
    Trash,
    Settings,
    Pause,
    Play,
    Power,
}

impl UiIcon {
    pub const ALL: [Self; 20] = [
        Self::AllTypes,
        Self::Text,
        Self::Image,
        Self::File,
        Self::Link,
        Self::Email,
        Self::Color,
        Self::Search,
        Self::ChevronDown,
        Self::Pin,
        Self::Check,
        Self::Paste,
        Self::Copy,
        Self::ExternalLink,
        Self::Folder,
        Self::Trash,
        Self::Settings,
        Self::Pause,
        Self::Play,
        Self::Power,
    ];

    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::AllTypes => "icons/ui/all_types.svg",
            Self::Text => "icons/types/text.svg",
            Self::Image => "icons/types/image.svg",
            Self::File => "icons/types/file.svg",
            Self::Link => "icons/types/link.svg",
            Self::Email => "icons/types/email.svg",
            Self::Color => "icons/types/color.svg",
            Self::Search => "icons/ui/search.svg",
            Self::ChevronDown => "icons/ui/chevron_down.svg",
            Self::Pin => "icons/ui/pin.svg",
            Self::Check => "icons/ui/check.svg",
            Self::Paste => "icons/ui/paste.svg",
            Self::Copy => "icons/ui/copy.svg",
            Self::ExternalLink => "icons/ui/external_link.svg",
            Self::Folder => "icons/ui/folder.svg",
            Self::Trash => "icons/ui/trash.svg",
            Self::Settings => "icons/ui/settings.svg",
            Self::Pause => "icons/ui/pause.svg",
            Self::Play => "icons/ui/play.svg",
            Self::Power => "icons/ui/power.svg",
        }
    }

    #[must_use]
    const fn bytes(self) -> &'static [u8] {
        match self {
            Self::AllTypes => include_bytes!("../../../../assets/icons/ui/all_types.svg"),
            Self::Text => include_bytes!("../../../../assets/icons/types/text.svg"),
            Self::Image => include_bytes!("../../../../assets/icons/types/image.svg"),
            Self::File => include_bytes!("../../../../assets/icons/types/file.svg"),
            Self::Link => include_bytes!("../../../../assets/icons/types/link.svg"),
            Self::Email => include_bytes!("../../../../assets/icons/types/email.svg"),
            Self::Color => include_bytes!("../../../../assets/icons/types/color.svg"),
            Self::Search => include_bytes!("../../../../assets/icons/ui/search.svg"),
            Self::ChevronDown => include_bytes!("../../../../assets/icons/ui/chevron_down.svg"),
            Self::Pin => include_bytes!("../../../../assets/icons/ui/pin.svg"),
            Self::Check => include_bytes!("../../../../assets/icons/ui/check.svg"),
            Self::Paste => include_bytes!("../../../../assets/icons/ui/paste.svg"),
            Self::Copy => include_bytes!("../../../../assets/icons/ui/copy.svg"),
            Self::ExternalLink => include_bytes!("../../../../assets/icons/ui/external_link.svg"),
            Self::Folder => include_bytes!("../../../../assets/icons/ui/folder.svg"),
            Self::Trash => include_bytes!("../../../../assets/icons/ui/trash.svg"),
            Self::Settings => include_bytes!("../../../../assets/icons/ui/settings.svg"),
            Self::Pause => include_bytes!("../../../../assets/icons/ui/pause.svg"),
            Self::Play => include_bytes!("../../../../assets/icons/ui/play.svg"),
            Self::Power => include_bytes!("../../../../assets/icons/ui/power.svg"),
        }
    }
}

/// Static GPUI asset provider backed by compile-time embedded SVG bytes.
pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let found = UiIcon::ALL
            .into_iter()
            .find(|icon| icon.path() == path)
            .map(|icon| Cow::Borrowed(icon.bytes()));
        Ok(found)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let items = UiIcon::ALL
            .into_iter()
            .map(UiIcon::path)
            .filter(|asset_path| path.is_empty() || asset_path.starts_with(path))
            .map(SharedString::from)
            .collect();
        Ok(items)
    }
}

#[must_use]
pub const fn content_type_icon(content_type: ContentType) -> UiIcon {
    match content_type {
        ContentType::Text => UiIcon::Text,
        ContentType::Image => UiIcon::Image,
        ContentType::File => UiIcon::File,
        ContentType::Link => UiIcon::Link,
        ContentType::Email => UiIcon::Email,
        ContentType::Color => UiIcon::Color,
    }
}

#[must_use]
pub const fn type_filter_icon(filter: TypeFilter) -> UiIcon {
    match filter {
        TypeFilter::All => UiIcon::AllTypes,
        TypeFilter::Text => UiIcon::Text,
        TypeFilter::Image => UiIcon::Image,
        TypeFilter::File => UiIcon::File,
        TypeFilter::Link => UiIcon::Link,
        TypeFilter::Email => UiIcon::Email,
        TypeFilter::Color => UiIcon::Color,
    }
}

/// Renders a monochrome SVG icon tinted to `color` via GPUI's alpha-mask SVG renderer.
pub fn render_icon(icon: UiIcon, size_px: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(icon.path())
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(color)
}

/// Decodes the embedded Capture Frame brand icon PNG into a GPUI `RenderImage`.
#[must_use]
pub fn load_brand_icon_render_image() -> Option<Arc<RenderImage>> {
    let rgba = image::load_from_memory_with_format(BRAND_ICON_PNG, ImageFormat::Png)
        .ok()?
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    let domain_rgba = RgbaImage::new(width, height, rgba.into_raw()).ok()?;
    rgba_to_render_image(&domain_rgba)
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource as _;

    use super::{EmbeddedAssets, UiIcon, load_brand_icon_render_image};

    #[test]
    fn test_all_ui_icons_load_valid_svg_bytes() {
        let assets = EmbeddedAssets;
        for icon in UiIcon::ALL {
            let loaded = assets
                .load(icon.path())
                .expect("asset load succeeds")
                .expect("icon path must be registered");
            assert!(!loaded.is_empty(), "{} must not be empty", icon.path());

            let text = std::str::from_utf8(&loaded).expect("SVG must be valid UTF-8");
            assert!(
                text.trim_start().starts_with("<svg"),
                "{} must start with <svg",
                icon.path()
            );
            assert!(
                text.contains("viewBox=\"0 0 24 24\""),
                "{} must use 24x24 viewBox",
                icon.path()
            );
            assert!(
                !text.contains("currentColor"),
                "{} must use explicit #000000 stroke/fill for GPUI alpha mask",
                icon.path()
            );
        }

        assert!(
            assets
                .load("icons/ui/does_not_exist.svg")
                .expect("missing load returns Ok(None)")
                .is_none()
        );
        assert_eq!(assets.list("icons/types").expect("list types").len(), 6);
        assert_eq!(assets.list("icons/ui").expect("list ui").len(), 14);
        assert_eq!(assets.list("").expect("list all").len(), UiIcon::ALL.len());
    }

    #[test]
    fn test_brand_icon_render_image_decodes() {
        let image = load_brand_icon_render_image().expect("embedded Capture Frame PNG decodes");
        let size = image.size(0);
        assert_eq!(size.width.0, 32);
        assert_eq!(size.height.0, 32);
    }
}
