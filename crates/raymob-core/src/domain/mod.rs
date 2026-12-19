pub mod classifier;
pub mod dedup;
mod item;
mod types;

pub use classifier::classify_snapshot;
pub use dedup::compute_content_hash;
pub use item::{
    ClassifiedClip, ClipItem, ClipPayload, ClipboardSnapshot, ContentType, RgbaImage,
    SourceAppInfo, TypeFilter,
};
pub use types::{
    BlobId, ClipId, ColorValue, ContentHash, EmailAddress, ExeName, HotkeyChord, HotkeyKey,
    HotkeyModifier, HttpUrl,
};
