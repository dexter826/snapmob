pub mod classifier;
pub mod dedup;
mod item;
pub mod link_preview;
mod types;

pub use classifier::classify_snapshot;
pub use dedup::compute_content_hash;
pub use item::{
    ClassifiedClip, ClipItem, ClipPayload, ClipboardSnapshot, ContentType, RgbaImage,
    SourceAppInfo, TypeFilter,
};
pub use link_preview::{
    HttpsUrlParts, LinkPreviewData, LinkPreviewScope, ParsedLinkMeta, classify_link_preview_scope,
    extract_host_lowercase, is_public_ip, parse_https_url_parts, parse_link_metadata,
    resolve_https_url,
};
pub use types::{
    BlobId, ClipId, ColorValue, ContentHash, EmailAddress, ExeName, HotkeyChord, HotkeyKey,
    HotkeyModifier, HttpUrl,
};
