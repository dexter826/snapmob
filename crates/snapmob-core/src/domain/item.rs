use std::path::PathBuf;

use super::{BlobId, ClipId, ColorValue, ContentHash, EmailAddress, ExeName, HttpUrl};
use crate::CoreError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentType {
    Text,
    Link,
    Email,
    Color,
    Image,
    File,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TypeFilter {
    #[default]
    All,
    Text,
    Link,
    Email,
    Color,
    Image,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipPayload {
    Text {
        text: String,
        char_count: usize,
        word_count: usize,
    },
    Link {
        url: HttpUrl,
    },
    Email {
        address: EmailAddress,
    },
    Color {
        raw: String,
        rgba: [u8; 4],
    },
    Image {
        blob_id: BlobId,
        width: u32,
        height: u32,
        byte_size: u64,
    },
    File {
        paths: Vec<PathBuf>,
        total_size: Option<u64>,
    },
}

impl ClipPayload {
    #[must_use]
    pub fn content_type(&self) -> ContentType {
        match self {
            Self::Text { .. } => ContentType::Text,
            Self::Link { .. } => ContentType::Link,
            Self::Email { .. } => ContentType::Email,
            Self::Color { .. } => ContentType::Color,
            Self::Image { .. } => ContentType::Image,
            Self::File { .. } => ContentType::File,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAppInfo {
    pub exe_name: ExeName,
    pub display_name: String,
    pub exe_path: Option<PathBuf>,
    pub icon_key: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ClipItem {
    pub id: ClipId,
    pub content_hash: ContentHash,
    pub content_type: ContentType,
    pub payload: ClipPayload,
    pub source_app: SourceAppInfo,
    pub is_pinned: bool,
    pub times_copied: u32,
    /// UTC Unix milliseconds.
    pub first_copied_at: i64,
    /// UTC Unix milliseconds.
    pub last_copied_at: i64,
}

impl PartialEq for ClipItem {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ClipItem {}

impl ClipItem {
    pub fn promote_duplicate(&mut self, source_app: SourceAppInfo, copied_at_ms: i64) {
        self.times_copied = self.times_copied.saturating_add(1);
        self.last_copied_at = copied_at_ms;
        self.source_app = source_app;
    }
}

/// Advertised formats and their independently extracted representations.
#[derive(Clone, Debug, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "clipboard formats coexist independently"
)]
pub struct ClipboardSnapshot {
    pub has_hdrop: bool,
    pub has_png: bool,
    pub has_dib: bool,
    pub has_unicode_text: bool,
    pub has_office_or_rich_text_formats: bool,
    pub hdrop_paths: Vec<PathBuf>,
    pub png: Option<RgbaImage>,
    pub dib: Option<RgbaImage>,
    pub unicode_text: Option<String>,
}

/// Top-down, tightly packed, straight-alpha RGBA8 pixels in row-major order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RgbaImage {
    /// # Errors
    /// Returns [`CoreError::InvalidRgbaImage`] if dimensions are zero or do not match the bytes.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, CoreError> {
        let expected = (u64::from(width) * u64::from(height)).checked_mul(4);
        if width == 0 || height == 0 || expected != Some(rgba.len() as u64) {
            return Err(CoreError::InvalidRgbaImage);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// A captured payload before storage assigns a clip ID or an image blob ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClassifiedClip {
    Text {
        text: String,
        char_count: usize,
        word_count: usize,
    },
    Link {
        url: HttpUrl,
    },
    Email {
        address: EmailAddress,
    },
    Color(ColorValue),
    Image(RgbaImage),
    File {
        paths: Vec<PathBuf>,
    },
}

impl ClassifiedClip {
    #[must_use]
    pub fn content_type(&self) -> ContentType {
        match self {
            Self::Text { .. } => ContentType::Text,
            Self::Link { .. } => ContentType::Link,
            Self::Email { .. } => ContentType::Email,
            Self::Color(_) => ContentType::Color,
            Self::Image(_) => ContentType::Image,
            Self::File { .. } => ContentType::File,
        }
    }
}
