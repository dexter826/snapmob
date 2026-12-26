mod clipboard;
mod retention;
mod search;
mod update_check;

pub use clipboard::{
    BlobCleanupFailure, ClipboardService, DeleteOutcome, IngestError, IngestOutcome, IngestResult,
};
pub use retention::RetentionPolicy;
pub use search::{SearchIndex, SearchRow, SearchSection, SearchSectionKind, fold_vietnamese};
pub use update_check::{
    LatestRelease, UpdateCheckOutcome, cached_update_release, parse_latest_release_json,
    parse_version_tag, resolve_update_check,
};
