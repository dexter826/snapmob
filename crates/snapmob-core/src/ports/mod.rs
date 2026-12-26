use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::Receiver;
use thiserror::Error;
pub use zeroize::Zeroizing;

use crate::config::AppearanceConfig;
use crate::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ClipboardSnapshot, ContentHash, HotkeyChord, HttpUrl,
    LinkPreviewData, LinkPreviewScope, RgbaImage, SourceAppInfo,
};

pub trait HistoryRepository {
    type Error: Error + Send + Sync + 'static;

    /// # Errors
    /// Returns an adapter error if the row cannot be read or decoded.
    fn get(&self, id: ClipId) -> Result<Option<ClipItem>, Self::Error>;
    /// Stream rows on the storage worker without loading all original payloads into memory.
    ///
    /// # Errors
    /// Returns an adapter error if a row cannot be read or decoded; earlier visits still occurred.
    fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> Result<(), Self::Error>;
    /// # Errors
    /// Returns an adapter error if the history metadata cannot be read.
    fn retention_entries(&self) -> Result<Vec<RetentionEntry>, Self::Error>;
    /// # Errors
    /// Returns [`InsertError::Uncommitted`] only if no row can reference the new blob.
    fn insert(&mut self, clip: NewClip) -> Result<ClipItem, InsertError<Self::Error>>;
    /// Update only the copy count, source app and last copied time on an existing hash.
    ///
    /// # Errors
    /// Returns an adapter error if looking up or updating the duplicate fails.
    fn record_duplicate(
        &mut self,
        hash: &ContentHash,
        source_app: &SourceAppInfo,
        copied_at_ms: i64,
    ) -> Result<Option<ClipItem>, Self::Error>;
    /// # Errors
    /// Returns an adapter error if persisting the pin toggle fails.
    fn toggle_pin(&mut self, id: ClipId) -> Result<Option<ClipItem>, Self::Error>;
    /// Update only the last copied timestamp, after a successful clipboard write.
    ///
    /// # Errors
    /// Returns an adapter error if persisting the timestamp fails.
    fn promote_on_recall(
        &mut self,
        id: ClipId,
        recalled_at_ms: i64,
    ) -> Result<Option<ClipItem>, Self::Error>;
    /// Delete in one transaction; only return committed rows and blobs with no remaining references.
    ///
    /// # Errors
    /// Returns an adapter error if the transaction cannot be confirmed. Do not delete blobs on error.
    fn delete(&mut self, ids: &[ClipId]) -> Result<Vec<DeletedClip>, Self::Error>;
}

#[derive(Debug, Error)]
pub enum InsertError<E: Error + 'static> {
    #[error("clip insert did not commit: {0}")]
    Uncommitted(#[source] E),
    #[error("clip insert commit state is unknown: {0}")]
    Unknown(#[source] E),
}

#[derive(Debug)]
pub struct NewClip {
    pub content_hash: ContentHash,
    pub payload: ClipPayload,
    pub source_app: SourceAppInfo,
    pub copied_at_ms: i64,
}

impl NewClip {
    #[must_use]
    pub fn with_id(self, id: ClipId) -> ClipItem {
        ClipItem {
            id,
            content_hash: self.content_hash,
            payload: self.payload,
            source_app: self.source_app,
            is_pinned: false,
            times_copied: 1,
            first_copied_at: self.copied_at_ms,
            last_copied_at: self.copied_at_ms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionEntry {
    pub id: ClipId,
    pub last_copied_at: i64,
    pub is_pinned: bool,
}

impl From<&ClipItem> for RetentionEntry {
    fn from(item: &ClipItem) -> Self {
        Self {
            id: item.id,
            last_copied_at: item.last_copied_at,
            is_pinned: item.is_pinned,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DeletedClip {
    pub id: ClipId,
    pub unreferenced_blob: Option<BlobId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteAllScope {
    UnpinnedOnly,
    All,
}

pub trait BlobStore {
    type Error: Error + Send + Sync + 'static;

    /// Write a fresh, exclusively owned blob ID. Apply the limit to the encoded PNG.
    ///
    /// # Errors
    /// Returns an adapter error if image encoding or the durable blob write fails.
    fn write(&mut self, image: &RgbaImage, max_image_mb: u32) -> Result<BlobWrite, Self::Error>;
    /// # Errors
    /// Returns an adapter error if the image is missing, unreadable or invalid.
    fn read(&self, id: &BlobId) -> Result<RgbaImage, Self::Error>;
    /// Deleting a missing blob is a successful no-op.
    ///
    /// # Errors
    /// Returns an adapter error if the existing blob cannot be removed.
    fn delete(&mut self, id: &BlobId) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum BlobWrite {
    Stored(StoredImage),
    TooLarge,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StoredImage {
    pub id: BlobId,
    /// Encoded PNG bytes, before storage encryption.
    pub byte_size: u64,
}

pub trait IconCache {
    type Error: Error + Send + Sync + 'static;

    /// # Errors
    /// Returns an adapter error if a cached icon exists but cannot be read or decoded.
    fn read(&self, key: &str) -> Result<Option<RgbaImage>, Self::Error>;
    /// # Errors
    /// Returns an adapter error if the icon cannot be saved.
    fn write(&mut self, key: &str, icon: &RgbaImage) -> Result<(), Self::Error>;
    /// Remove all cached icons from memory and persistent storage.
    ///
    /// # Errors
    /// Returns an adapter error if cached icon storage cannot be cleared.
    fn clear(&mut self) -> Result<(), Self::Error>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedLinkPage {
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image: Option<RgbaImage>,
}

pub trait LinkPreviewCache: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    /// Read a cached 32x32 host favicon from memory or persistent storage.
    ///
    /// # Errors
    /// Returns an adapter error if a cached favicon exists but cannot be read or decoded.
    fn read_favicon(&self, host: &str) -> Result<Option<RgbaImage>, Self::Error>;
    /// Persist a 32x32 host favicon and update the in-memory cache.
    ///
    /// # Errors
    /// Returns an adapter error if the favicon cannot be validated, encoded, or stored.
    fn write_favicon(&self, host: &str, icon: &RgbaImage) -> Result<(), Self::Error>;
    /// Read cached page metadata and optional Open Graph preview image.
    ///
    /// # Errors
    /// Returns an adapter error if cached page data cannot be read or decoded.
    fn read_page(&self, url: &str) -> Result<Option<Arc<CachedLinkPage>>, Self::Error>;
    /// Persist page metadata and optional Open Graph preview image.
    ///
    /// # Errors
    /// Returns an adapter error if page data cannot be validated, encoded, or stored.
    fn write_page(&self, url: &str, page: &CachedLinkPage) -> Result<(), Self::Error>;
    /// Clear all cached favicons and pages from memory and persistent storage.
    ///
    /// # Errors
    /// Returns an adapter error if cached data cannot be cleared.
    fn clear(&self) -> Result<(), Self::Error>;
}

#[derive(Debug, Error)]
pub enum SecretStoreError {
    #[error("protected secret is corrupted or unusable: {0}")]
    UnusableKey(#[source] Box<dyn Error + Send + Sync>),
    #[error("secret store backend failed: {0}")]
    Backend(#[source] Box<dyn Error + Send + Sync>),
}

pub trait SecretStore {
    /// # Errors
    /// Returns a platform error if the secret cannot be protected.
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretStoreError>;
    /// # Errors
    /// Returns a platform error if the secret cannot be unprotected.
    fn unprotect(&self, protected: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError>;
}

#[derive(Debug)]
pub struct ClipboardEvent {
    pub snapshot: ClipboardSnapshot,
    pub source_app: SourceAppInfo,
    /// UTC Unix milliseconds.
    pub copied_at_ms: i64,
}

pub trait ClipboardWatcher {
    /// The worker is the sole receiver of clipboard events.
    fn events(&self) -> &Receiver<ClipboardEvent>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyBackendKind {
    RegisterHotKey,
    LowLevelHook,
}

#[derive(Debug)]
pub struct HotkeyEvent<T> {
    pub target: Option<T>,
}

pub trait HotkeyManager {
    type Error: Error + Send + Sync + 'static;
    type Target;

    fn events(&self) -> &Receiver<HotkeyEvent<Self::Target>>;
    /// # Errors
    /// Returns a platform error if the chord cannot be registered.
    fn rebind(&self, chord: &HotkeyChord) -> Result<HotkeyBackendKind, Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteOutcome {
    Pasted,
    CopiedOnly,
    CopiedElevatedTarget,
    CopiedTargetGone,
}

pub enum PasteContent<'a> {
    Text(&'a str),
    Image(&'a RgbaImage),
    Files(&'a [PathBuf]),
    FilePaths(&'a [PathBuf]),
}

pub trait PasteEngine {
    type Error: Error + Send + Sync + 'static;
    type Target;

    /// Write and suppress the self-capture.
    ///
    /// # Errors
    /// Returns a platform error if the write fails.
    fn write_clipboard(&self, content: PasteContent<'_>) -> Result<(), Self::Error>;
    /// Attempt to paste after a successful write; fallbacks leave the written clipboard intact.
    ///
    /// # Errors
    /// Returns a platform error for unexpected failure to deliver the paste command.
    fn paste_to(&self, target: Option<&Self::Target>) -> Result<PasteOutcome, Self::Error>;
}

pub trait AppInfoProvider {
    type Error: Error + Send + Sync + 'static;
    type Target;

    /// Resolve a captured target, or discover the current clipboard source if `window` is `None`.
    ///
    /// # Errors
    /// Returns a platform error if discovery fails.
    fn source_app(
        &self,
        window: Option<&Self::Target>,
    ) -> Result<Option<SourceAppInfo>, Self::Error>;
    /// # Errors
    /// Returns a platform error if an available icon cannot be extracted.
    fn extract_icon_rgba_32(&self, exe_path: &Path) -> Result<Option<RgbaImage>, Self::Error>;
}

pub trait WindowController {
    type Error: Error + Send + Sync + 'static;
    type Target;

    fn capture_target(&self) -> Option<Self::Target>;
    /// # Errors
    /// Returns a platform error if the popup cannot be positioned or shown.
    fn show(&self, target: Option<&Self::Target>) -> Result<(), Self::Error>;
    /// # Errors
    /// Returns a platform error if the popup cannot be hidden.
    fn hide(&self) -> Result<(), Self::Error>;
    /// # Errors
    /// Returns a platform error if the popup appearance cannot be applied.
    fn apply_appearance(&self, appearance: AppearanceConfig) -> Result<(), Self::Error>;
    /// # Errors
    /// Returns a platform error if the theme setting cannot be read.
    fn system_is_dark(&self) -> Result<bool, Self::Error>;
    fn system_theme_changes(&self) -> &Receiver<bool>;
}

pub trait StartupManager {
    type Error: Error + Send + Sync + 'static;

    /// # Errors
    /// Returns a platform error if the startup registration cannot be read.
    fn is_enabled(&self) -> Result<bool, Self::Error>;
    /// # Errors
    /// Returns a platform error if the startup registration cannot be changed.
    fn set_enabled(&self, enabled: bool) -> Result<(), Self::Error>;
}

pub trait ShellLauncher {
    type Error: Error + Send + Sync + 'static;

    /// # Errors
    /// Returns a platform error if the default browser cannot be launched.
    fn open_url(&self, url: &HttpUrl) -> Result<(), Self::Error>;
    /// # Errors
    /// Returns a platform error if the path cannot be revealed.
    fn reveal_in_explorer(&self, path: &Path) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkPreviewFetchError {
    #[error("link preview fetch cancelled")]
    Cancelled,
    #[error("link preview URL blocked by policy")]
    Blocked,
    #[error("link preview fetch failed")]
    Transient,
    #[error("no preview metadata available")]
    NoMetadata,
}

pub trait LinkPreviewFetcher: Send + Sync {
    /// Closing the cancellation channel cancels the network request.
    ///
    /// # Errors
    /// Returns a typed error distinguishing cancellation, policy blocks,
    /// transient failures, and pages with no extractable metadata.
    fn fetch(
        &self,
        url: &HttpUrl,
        scope: LinkPreviewScope,
        cancel: &async_channel::Receiver<()>,
    ) -> Result<LinkPreviewData, LinkPreviewFetchError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UpdateFetchError {
    #[error("update check cancelled")]
    Cancelled,
    #[error("update check timed out")]
    TimedOut,
    #[error("could not reach the release endpoint")]
    Transport,
    #[error("release endpoint returned HTTP {0}")]
    HttpStatus(u16),
    #[error("release endpoint rate limit reached")]
    RateLimited,
    #[error("invalid release response")]
    InvalidResponse,
}

pub trait UpdateReleaseFetcher: Send + Sync {
    /// Closing the cancellation channel cancels the network request.
    ///
    /// # Errors
    /// Returns an error on cancellation, timeout, or an unsuccessful response.
    fn fetch_latest_release_json(
        &self,
        cancel: &async_channel::Receiver<()>,
    ) -> Result<String, UpdateFetchError>;
}
