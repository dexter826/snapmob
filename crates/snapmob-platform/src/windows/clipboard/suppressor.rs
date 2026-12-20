use parking_lot::Mutex;
use snapmob_core::domain::ExeName;

pub(super) const PRIVACY_EXCLUDE_MONITOR: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub(super) const PRIVACY_VIEWER_IGNORE: &str = "Clipboard Viewer Ignore";
pub(super) const PRIVACY_CAN_INCLUDE_HISTORY: &str = "CanIncludeInClipboardHistory";

/// Coordinates self-write suppression between [`WinPasteEngine`](crate::windows::WinPasteEngine) and
/// [`WinClipboardWatcher`](super::WinClipboardWatcher) so `SnapMOB`'s own clipboard writes are ignored exactly once.
#[derive(Default)]
pub struct SelfWriteSuppressor {
    pending_sequence: Mutex<Option<u32>>,
}

impl SelfWriteSuppressor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `sequence` so the next `WM_CLIPBOARDUPDATE` observing that exact clipboard
    /// sequence number is ignored once.
    pub fn suppress_next(&self, sequence: u32) {
        *self.pending_sequence.lock() = Some(sequence);
    }

    /// Returns `true` at most once if `sequence` matches the registered self-write sequence.
    /// Non-matching (external) sequence numbers are never swallowed.
    #[must_use]
    pub fn should_ignore(&self, sequence: u32) -> bool {
        let mut pending = self.pending_sequence.lock();
        if *pending == Some(sequence) {
            *pending = None;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PrivacyFormatFlags {
    pub(super) exclude_from_monitor: bool,
    pub(super) viewer_ignore: bool,
    pub(super) can_include_in_history: Option<u32>,
}

#[must_use]
pub(super) const fn is_privacy_excluded(flags: PrivacyFormatFlags) -> bool {
    flags.exclude_from_monitor
        || flags.viewer_ignore
        || matches!(flags.can_include_in_history, Some(0))
}

#[must_use]
pub(super) fn is_app_excluded(exe_name: &ExeName, excluded_apps: &[ExeName]) -> bool {
    let candidate = exe_name.as_str();
    excluded_apps.iter().any(|excluded| {
        let target = excluded.as_str();
        if candidate.is_ascii() && target.is_ascii() {
            candidate.eq_ignore_ascii_case(target)
        } else {
            candidate.to_lowercase() == target.to_lowercase()
        }
    })
}
