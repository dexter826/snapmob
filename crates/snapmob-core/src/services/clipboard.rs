use std::error::Error;

use thiserror::Error;

use super::RetentionPolicy;
use crate::domain::{
    BlobId, ClassifiedClip, ClipId, ClipItem, ClipPayload, classify_snapshot, compute_content_hash,
};
use crate::ports::{
    BlobStore, BlobWrite, ClipboardEvent, DeleteAllScope, HistoryRepository, InsertError, NewClip,
};

#[derive(Debug)]
pub struct BlobCleanupFailure<E> {
    pub blob_id: BlobId,
    pub error: E,
}

#[derive(Debug)]
pub struct DeleteOutcome<E> {
    pub deleted: Vec<ClipId>,
    pub cleanup_failures: Vec<BlobCleanupFailure<E>>,
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "keep the common recorded outcome allocation-free"
)]
pub enum IngestOutcome {
    Ignored,
    ImageExceedsLimit,
    Recorded { item: ClipItem },
}

#[derive(Debug, Error)]
pub enum IngestError<R: Error + 'static, B: Error + 'static> {
    #[error("history lookup or duplicate update failed: {0}")]
    History(#[source] R),
    #[error("image write failed: {0}")]
    BlobWrite(#[source] B),
    #[error("history insert failed: {error}")]
    Insert {
        #[source]
        error: InsertError<R>,
        cleanup_failure: Option<BlobCleanupFailure<B>>,
    },
}

pub type IngestResult<R, B> = Result<IngestOutcome, IngestError<R, B>>;

struct MaterializedPayload {
    payload: ClipPayload,
    new_blob: Option<BlobId>,
}

/// Owns the history and blob adapters on a single storage worker.
pub struct ClipboardService<R, B> {
    repository: R,
    blobs: B,
}

impl<R: HistoryRepository, B: BlobStore> ClipboardService<R, B> {
    #[must_use]
    pub fn new(repository: R, blobs: B) -> Self {
        Self { repository, blobs }
    }

    pub fn repository(&self) -> &R {
        &self.repository
    }

    pub fn blobs(&self) -> &B {
        &self.blobs
    }

    /// Records a copy. The owning worker schedules retention separately.
    ///
    /// # Errors
    /// Returns errors for blob writes, duplicate updates or inserts.
    pub fn ingest(
        &mut self,
        event: ClipboardEvent,
        hmac_key: &[u8; 32],
        max_image_mb: u32,
    ) -> IngestResult<R::Error, B::Error> {
        let Some(classified) = classify_snapshot(event.snapshot) else {
            return Ok(IngestOutcome::Ignored);
        };
        let content_hash = compute_content_hash(hmac_key, &classified);
        let duplicate = self
            .repository
            .record_duplicate(&content_hash, &event.source_app, event.copied_at_ms)
            .map_err(IngestError::History)?;
        if let Some(item) = duplicate {
            return Ok(IngestOutcome::Recorded { item });
        }
        let Some(materialized) = self.materialize_payload(classified, max_image_mb)? else {
            return Ok(IngestOutcome::ImageExceedsLimit);
        };
        let clip = NewClip {
            content_hash,
            payload: materialized.payload,
            source_app: event.source_app,
            copied_at_ms: event.copied_at_ms,
        };
        let item = self.insert_with_rollback_cleanup(clip, materialized.new_blob)?;
        Ok(IngestOutcome::Recorded { item })
    }

    fn materialize_payload(
        &mut self,
        classified: ClassifiedClip,
        max_image_mb: u32,
    ) -> Result<Option<MaterializedPayload>, IngestError<R::Error, B::Error>> {
        let (payload, new_blob) = match classified {
            ClassifiedClip::Text {
                text,
                char_count,
                word_count,
            } => (
                ClipPayload::Text {
                    text,
                    char_count,
                    word_count,
                },
                None,
            ),
            ClassifiedClip::Link { url } => (ClipPayload::Link { url }, None),
            ClassifiedClip::Email { address } => (ClipPayload::Email { address }, None),
            ClassifiedClip::Color(color) => (
                ClipPayload::Color {
                    raw: color.raw().to_owned(),
                    rgba: color.rgba(),
                },
                None,
            ),
            ClassifiedClip::File { paths } => (
                ClipPayload::File {
                    paths,
                    total_size: None,
                },
                None,
            ),
            ClassifiedClip::Image(image) => {
                let BlobWrite::Stored(stored) = self
                    .blobs
                    .write(&image, max_image_mb)
                    .map_err(IngestError::BlobWrite)?
                else {
                    return Ok(None);
                };
                let new_blob = Some(stored.id.clone());
                let payload = ClipPayload::Image {
                    blob_id: stored.id,
                    width: image.width(),
                    height: image.height(),
                    byte_size: stored.byte_size,
                };
                (payload, new_blob)
            }
        };
        Ok(Some(MaterializedPayload { payload, new_blob }))
    }

    fn insert_with_rollback_cleanup(
        &mut self,
        clip: NewClip,
        new_blob: Option<BlobId>,
    ) -> Result<ClipItem, IngestError<R::Error, B::Error>> {
        self.repository.insert(clip).map_err(|error| {
            let cleanup_failure = if matches!(error, InsertError::Uncommitted(_)) {
                new_blob.and_then(|id| self.cleanup_blob(id))
            } else {
                None
            };
            IngestError::Insert {
                error,
                cleanup_failure,
            }
        })
    }

    /// # Errors
    /// Returns a repository error if the update fails.
    pub fn toggle_pin(&mut self, id: ClipId) -> Result<Option<ClipItem>, R::Error> {
        self.repository.toggle_pin(id)
    }

    /// # Errors
    /// Returns a repository error if the update fails.
    pub fn promote_on_recall(
        &mut self,
        id: ClipId,
        now_ms: i64,
    ) -> Result<Option<ClipItem>, R::Error> {
        self.repository.promote_on_recall(id, now_ms)
    }

    /// The UI must confirm deletion of a pinned item before invoking this explicit action.
    ///
    /// # Errors
    /// Returns a repository error if the deletion fails before successful commit.
    pub fn delete_item(&mut self, id: ClipId) -> Result<DeleteOutcome<B::Error>, R::Error> {
        self.delete(&[id])
    }

    /// # Errors
    /// Returns a repository error if reading or deleting history fails.
    pub fn delete_all(
        &mut self,
        scope: DeleteAllScope,
    ) -> Result<DeleteOutcome<B::Error>, R::Error> {
        let ids: Vec<_> = self
            .repository
            .retention_entries()?
            .into_iter()
            .filter(|entry| scope == DeleteAllScope::All || !entry.is_pinned)
            .map(|entry| entry.id)
            .collect();
        self.delete(&ids)
    }

    /// # Errors
    /// Returns a repository error if reading or deleting history fails.
    pub fn run_retention(
        &mut self,
        policy: RetentionPolicy,
        now_ms: i64,
    ) -> Result<DeleteOutcome<B::Error>, R::Error> {
        let ids = policy.evaluate(&self.repository.retention_entries()?, now_ms);
        self.delete(&ids)
    }

    fn delete(&mut self, ids: &[ClipId]) -> Result<DeleteOutcome<B::Error>, R::Error> {
        let mut result = DeleteOutcome {
            deleted: Vec::new(),
            cleanup_failures: Vec::new(),
        };
        if !ids.is_empty() {
            for row in self.repository.delete(ids)? {
                result.deleted.push(row.id);
                if let Some(failure) = row.unreferenced_blob.and_then(|id| self.cleanup_blob(id)) {
                    result.cleanup_failures.push(failure);
                }
            }
        }
        Ok(result)
    }

    fn cleanup_blob(&mut self, blob_id: BlobId) -> Option<BlobCleanupFailure<B::Error>> {
        self.blobs
            .delete(&blob_id)
            .err()
            .map(|error| BlobCleanupFailure { blob_id, error })
    }
}
