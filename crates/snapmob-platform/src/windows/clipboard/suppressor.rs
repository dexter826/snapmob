use std::collections::VecDeque;

use parking_lot::Mutex;
use snapmob_core::domain::ExeName;

pub(super) const PRIVACY_EXCLUDE_MONITOR: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub(super) const PRIVACY_VIEWER_IGNORE: &str = "Clipboard Viewer Ignore";
pub(super) const PRIVACY_CAN_INCLUDE_HISTORY: &str = "CanIncludeInClipboardHistory";

const MAX_PENDING_SEQUENCES: usize = 8;

/// Coordinates self-write suppression between [`WinPasteEngine`](crate::windows::WinPasteEngine) and
/// [`WinClipboardWatcher`](super::WinClipboardWatcher) so `SnapMOB`'s own clipboard writes are ignored exactly once.
#[derive(Default)]
pub struct SelfWriteSuppressor {
    pending_sequences: Mutex<VecDeque<u32>>,
}

impl SelfWriteSuppressor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `sequence` so the next `WM_CLIPBOARDUPDATE` observing that exact clipboard
    /// sequence number is ignored once. Bounded to the most recent self-writes so rapid
    /// back-to-back writes never overwrite an unconsumed sequence.
    pub fn suppress_next(&self, sequence: u32) {
        let mut pending = self.pending_sequences.lock();
        if pending.len() >= MAX_PENDING_SEQUENCES {
            let _ = pending.pop_front();
        }
        pending.push_back(sequence);
    }

    /// Returns `true` at most once if `sequence` matches a registered self-write sequence.
    /// Non-matching (external) sequence numbers are never swallowed.
    #[must_use]
    pub fn should_ignore(&self, sequence: u32) -> bool {
        let mut pending = self.pending_sequences.lock();
        if let Some(index) = pending.iter().position(|&queued| queued == sequence) {
            let _ = pending.remove(index);
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HistoryPrivacyFlag {
    #[default]
    Absent,
    Allowed,
    ExcludedOrUnreadable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PrivacyFormatFlags {
    pub(super) exclude_from_monitor: bool,
    pub(super) viewer_ignore: bool,
    pub(super) can_include_in_history: HistoryPrivacyFlag,
}

#[must_use]
pub(super) const fn is_privacy_excluded(flags: PrivacyFormatFlags) -> bool {
    flags.exclude_from_monitor
        || flags.viewer_ignore
        || matches!(
            flags.can_include_in_history,
            HistoryPrivacyFlag::ExcludedOrUnreadable
        )
}

#[must_use]
pub(super) fn is_app_excluded(exe_name: &ExeName, excluded_apps: &[ExeName]) -> bool {
    excluded_apps
        .iter()
        .any(|excluded| exe_name.matches(excluded))
}
