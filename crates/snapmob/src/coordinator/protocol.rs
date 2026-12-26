use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::{Receiver, Sender, select};
use gpui::RenderImage;
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode, Config, ThemeMode},
    domain::{
        BlobId, ClipId, ClipItem, ContentType, ExeName, HotkeyChord, HttpUrl, RgbaImage, TypeFilter,
    },
    ports::{DeleteAllScope, HotkeyBackendKind, PasteOutcome},
    services::{SearchSectionKind, UpdateCheckOutcome},
};
use snapmob_platform::{SelfWriteSuppressor, WinHotkeyManager, WindowTarget};
use snapmob_storage::OpenedStorage;

/// Verbatim notice shown when auto-paste cannot send input to an elevated target window.
pub const ADMIN_PASTE_NOTICE: &str =
    "Target window runs as Administrator — copied to clipboard, press Ctrl+V";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    Default,
    FilePaths,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiNotification {
    pub kind: NotificationKind,
    pub message: String,
}

impl UiNotification {
    #[must_use]
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Info,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Warning,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Error,
            message: message.into(),
        }
    }
}

/// Returns whether the popup should resurface after a paste attempt so the user sees a
/// fallback or error notice instead of having it swallowed on the hidden window.
#[must_use]
pub fn should_surface_paste_notice(
    outcome: PasteOutcome,
    notification: Option<&UiNotification>,
) -> bool {
    match outcome {
        PasteOutcome::CopiedElevatedTarget | PasteOutcome::CopiedTargetGone => true,
        PasteOutcome::Pasted => false,
        PasteOutcome::CopiedOnly => notification.is_some_and(|notice| {
            matches!(
                notice.kind,
                NotificationKind::Warning | NotificationKind::Error
            )
        }),
    }
}

#[must_use]
pub fn notification_for_paste_outcome(outcome: PasteOutcome) -> Option<UiNotification> {
    match outcome {
        PasteOutcome::Pasted => None,
        PasteOutcome::CopiedOnly => Some(UiNotification::info("Copied to clipboard")),
        PasteOutcome::CopiedElevatedTarget => Some(UiNotification::warning(ADMIN_PASTE_NOTICE)),
        PasteOutcome::CopiedTargetGone => Some(UiNotification::info(
            "Target window closed — copied to clipboard",
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipListEntry {
    pub id: ClipId,
    pub content_type: ContentType,
    pub snippet: String,
    pub is_pinned: bool,
    pub color_rgba: Option<[u8; 4]>,
    pub image_blob_id: Option<BlobId>,
    pub link_host: Option<String>,
    pub can_fetch_favicon: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListRow {
    SectionHeader(SearchSectionKind),
    Entry(ClipListEntry),
}

impl ListRow {
    #[must_use]
    pub const fn entry_id(&self) -> Option<ClipId> {
        match self {
            Self::SectionHeader(_) => None,
            Self::Entry(entry) => Some(entry.id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigPatch {
    SetRetentionDays(Option<u32>),
    SetMaxItems(u32),
    SetMaxImageMb(u32),
    SetThemeMode(ThemeMode),
    SetBackdropMode(BackdropMode),
    SetLaunchAtStartup(bool),
    SetFetchLinkPreviews(bool),
    SetCheckForUpdates(bool),
    SetHotkey(HotkeyChord),
    AddExcludedApp(ExeName),
    RemoveExcludedApp(ExeName),
}

#[derive(Clone, Debug)]
pub struct LinkPreviewRender {
    pub title: Option<String>,
    pub og_image: Option<Arc<RenderImage>>,
}

#[derive(Clone, Debug)]
pub struct AppStateSnapshot {
    pub rows: Vec<ListRow>,
    pub total_items: usize,
    pub is_paused: bool,
    pub appearance: AppearanceConfig,
    pub is_unfiltered: bool,
    pub link_media_epoch: u64,
}

#[derive(Debug)]
pub enum UiCommand {
    PopupOpened {
        target: Option<WindowTarget>,
    },
    PopupHidden,
    QueryChanged {
        query: String,
        filter: TypeFilter,
    },
    SelectItem {
        id: ClipId,
        request_id: u64,
        refresh_metadata_only: bool,
    },
    Paste {
        id: ClipId,
        mode: PasteMode,
        target: Option<WindowTarget>,
    },
    CopyOnly {
        id: ClipId,
    },
    CopyText {
        text: String,
    },
    TogglePin {
        id: ClipId,
    },
    TogglePause,
    DeleteItem {
        id: ClipId,
    },
    DeleteAll {
        scope: DeleteAllScope,
    },
    OpenUrl {
        url: HttpUrl,
    },
    OpenItemUrl {
        id: ClipId,
    },
    RevealItemInExplorer {
        id: ClipId,
    },
    RequestImageThumbnails(Vec<BlobId>),
    RequestLinkFavicons(Vec<String>),
    PatchConfig(ConfigPatch),
    CheckForUpdates {
        manual: bool,
    },
    #[cfg(test)]
    Shutdown,
}

#[derive(Debug)]
pub enum UiEvent {
    StateUpdated(AppStateSnapshot),
    ConfigUpdated {
        config: Config,
        active_hotkey_backend: Option<HotkeyBackendKind>,
    },
    SelectedItemLoaded {
        request_id: u64,
        item: Option<ClipItem>,
        preserve_preview: bool,
    },
    PreviewDecoded {
        request_id: u64,
        blob_id: BlobId,
        image: Arc<RenderImage>,
    },
    PreviewFailed {
        request_id: u64,
        blob_id: BlobId,
    },
    ImageThumbnailLoaded {
        blob_id: BlobId,
        image: Arc<RenderImage>,
    },
    ImageThumbnailFailed {
        blob_id: BlobId,
    },
    FaviconLoaded {
        host: String,
        image: Arc<RenderImage>,
        epoch: u64,
    },
    LinkPreviewLoaded {
        url: String,
        preview: LinkPreviewRender,
        epoch: u64,
    },
    IconResolved {
        icon_key: String,
        icon: Arc<RgbaImage>,
    },
    ActiveTargetResolved {
        target: Option<WindowTarget>,
        display_name: Option<String>,
    },
    PasteCompleted {
        notification: Option<UiNotification>,
        surface_popup: bool,
    },
    PauseChanged {
        is_paused: bool,
    },
    UpdateCheckStarted {
        manual: bool,
    },
    UpdateCheckCompleted {
        manual: bool,
        outcome: UpdateCheckOutcome,
    },
    Notification(UiNotification),
}

pub struct CoordinatorInit {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: Config,
    pub storage: OpenedStorage,
    pub suppressor: Arc<SelfWriteSuppressor>,
    pub paused: Arc<AtomicBool>,
    pub hotkey: Option<WinHotkeyManager>,
    pub initial_notifications: Vec<UiNotification>,
}

/// Sends a UI event unless shutdown has been requested, preventing quit deadlocks even when
/// the bounded UI event channel is full and no longer being drained.
pub(super) fn emit_event(
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
    event: UiEvent,
) {
    if shutdown_flag.load(Ordering::Acquire) {
        return;
    }
    select! {
        send(events_tx, event) -> _ => {}
        recv(shutdown_rx) -> _ => {}
    }
}

#[must_use]
pub fn now_unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
