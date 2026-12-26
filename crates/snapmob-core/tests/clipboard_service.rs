use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use snapmob_core::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ClipboardSnapshot, ContentHash, ContentType, ExeName,
    RgbaImage, SourceAppInfo,
};
use snapmob_core::ports::{
    BlobStore, BlobWrite, ClipboardEvent, DeleteAllScope, DeletedClip, HistoryRepository,
    InsertError, NewClip, RetentionEntry, StoredImage,
};
use snapmob_core::services::{ClipboardService, IngestError, IngestOutcome, RetentionPolicy};

const KEY: [u8; 32] = [7; 32];
const IMAGE_LIMIT_MB: u32 = 25;

#[derive(Default)]
struct MemoryHistory {
    items: HashMap<ClipId, ClipItem>,
    next_id: i64,
    insert_failure: Option<bool>,
    fail_duplicate: bool,
    fail_delete: bool,
    retention_reads: Cell<usize>,
}

impl HistoryRepository for MemoryHistory {
    type Error = io::Error;

    fn get(&self, id: ClipId) -> io::Result<Option<ClipItem>> {
        Ok(self.items.get(&id).cloned())
    }

    fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> io::Result<()> {
        self.items.values().for_each(visit);
        Ok(())
    }

    fn retention_entries(&self) -> io::Result<Vec<RetentionEntry>> {
        self.retention_reads.set(self.retention_reads.get() + 1);
        Ok(self.items.values().map(RetentionEntry::from).collect())
    }

    fn insert(&mut self, clip: NewClip) -> Result<ClipItem, InsertError<io::Error>> {
        let failure = self.insert_failure.take();
        if failure == Some(false) {
            return Err(InsertError::Uncommitted(io::Error::other(
                "insert rejected",
            )));
        }
        self.next_id += 1;
        let item = clip.with_id(ClipId::new(self.next_id).unwrap());
        self.items.insert(item.id, item.clone());
        if failure == Some(true) {
            return Err(InsertError::Unknown(io::Error::other("connection lost")));
        }
        Ok(item)
    }

    fn record_duplicate(
        &mut self,
        hash: &ContentHash,
        source_app: &SourceAppInfo,
        copied_at_ms: i64,
    ) -> io::Result<Option<ClipItem>> {
        if self.fail_duplicate {
            return Err(io::Error::other("duplicate lookup failed"));
        }
        let item = self
            .items
            .values_mut()
            .find(|item| &item.content_hash == hash);
        Ok(item.map(|item| {
            item.promote_duplicate(source_app.clone(), copied_at_ms);
            item.clone()
        }))
    }

    fn toggle_pin(&mut self, id: ClipId) -> io::Result<Option<ClipItem>> {
        Ok(self.items.get_mut(&id).map(|item| {
            item.is_pinned = !item.is_pinned;
            item.clone()
        }))
    }

    fn promote_on_recall(
        &mut self,
        id: ClipId,
        recalled_at_ms: i64,
    ) -> io::Result<Option<ClipItem>> {
        Ok(self.items.get_mut(&id).map(|item| {
            item.last_copied_at = recalled_at_ms;
            item.clone()
        }))
    }

    fn delete(&mut self, ids: &[ClipId]) -> io::Result<Vec<DeletedClip>> {
        if self.fail_delete {
            return Err(io::Error::other("delete rolled back"));
        }
        Ok(ids
            .iter()
            .filter_map(|id| self.items.remove(id))
            .map(|item| DeletedClip {
                id: item.id,
                unreferenced_blob: match item.payload {
                    ClipPayload::Image { blob_id, .. } => Some(blob_id),
                    _ => None,
                },
            })
            .collect())
    }
}

#[derive(Default)]
struct MemoryBlobs {
    images: HashMap<BlobId, RgbaImage>,
    writes: usize,
    encoded_byte_size: Option<u64>,
    fail_write: bool,
    fail_delete: bool,
}

impl BlobStore for MemoryBlobs {
    type Error = io::Error;

    fn write(&mut self, image: &RgbaImage, max_image_mb: u32) -> io::Result<BlobWrite> {
        if self.fail_write {
            return Err(io::Error::other("disk full"));
        }
        let byte_size = self.encoded_byte_size.unwrap_or(40);
        if byte_size > u64::from(max_image_mb) * 1024 * 1024 {
            return Ok(BlobWrite::TooLarge);
        }
        self.writes += 1;
        let id = BlobId::new(&format!("image-{}", self.writes)).unwrap();
        self.images.insert(id.clone(), image.clone());
        Ok(BlobWrite::Stored(StoredImage { id, byte_size }))
    }

    fn read(&self, id: &BlobId) -> io::Result<RgbaImage> {
        self.images
            .get(id)
            .cloned()
            .ok_or(io::ErrorKind::NotFound.into())
    }

    fn delete(&mut self, id: &BlobId) -> io::Result<()> {
        if self.fail_delete {
            return Err(io::Error::other("file in use"));
        }
        self.images.remove(id);
        Ok(())
    }
}

fn event(value: u8, app: &str, time: i64) -> ClipboardEvent {
    ClipboardEvent {
        snapshot: ClipboardSnapshot {
            has_png: true,
            png: Some(RgbaImage::new(1, 1, vec![value, 22, 33, 255]).unwrap()),
            ..ClipboardSnapshot::default()
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse(app).unwrap(),
            display_name: app.into(),
            exe_path: None,
            icon_key: None,
        },
        copied_at_ms: time,
    }
}

fn blob(item: &ClipItem) -> &BlobId {
    let ClipPayload::Image { blob_id, .. } = &item.payload else {
        panic!("expected an image")
    };
    blob_id
}

#[test]
fn test_ingest_dedup_and_retention_cleans_blobs() {
    let mut clips = ClipboardService::new(MemoryHistory::default(), MemoryBlobs::default());
    let IngestOutcome::Recorded { item: original } = clips
        .ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB)
        .unwrap()
    else {
        panic!("expected an insert");
    };
    assert!(clips.toggle_pin(original.id).unwrap().unwrap().is_pinned);
    let IngestOutcome::Recorded { item: duplicate } = clips
        .ingest(event(1, "b.exe", 20), &KEY, IMAGE_LIMIT_MB)
        .unwrap()
    else {
        panic!("expected a duplicate update");
    };
    assert_eq!(duplicate.id, original.id);
    assert_eq!(duplicate.times_copied, 2);
    assert_eq!(duplicate.first_copied_at, 10);
    assert_eq!(duplicate.last_copied_at, 20);
    assert_eq!(duplicate.source_app.exe_name.as_str(), "b.exe");
    assert!(duplicate.is_pinned);
    assert_eq!(duplicate.payload, original.payload);
    let IngestOutcome::Recorded { item: old } = clips
        .ingest(event(2, "a.exe", 30), &KEY, IMAGE_LIMIT_MB)
        .unwrap()
    else {
        panic!("expected a second image");
    };
    let IngestOutcome::Recorded { item: latest } = clips
        .ingest(event(3, "a.exe", 40), &KEY, IMAGE_LIMIT_MB)
        .unwrap()
    else {
        panic!("expected a third image");
    };
    assert_eq!(clips.repository().retention_reads.get(), 0);
    assert!(clips.repository().get(old.id).unwrap().is_some());
    assert!(clips.blobs().read(blob(&old)).is_ok());
    let deletion = clips
        .run_retention(
            RetentionPolicy {
                retention_days: 90,
                max_items: 2,
            },
            40,
        )
        .unwrap();
    assert_eq!(clips.repository().retention_reads.get(), 1);
    assert_eq!(deletion.deleted, [old.id]);
    assert!(deletion.cleanup_failures.is_empty());
    assert_eq!(clips.blobs().writes, 3);
    assert!(clips.repository().get(old.id).unwrap().is_none());
    assert!(clips.blobs().read(blob(&old)).is_err());
    assert_eq!(
        clips.blobs().read(blob(&latest)).unwrap().rgba(),
        [3, 22, 33, 255]
    );
    assert_eq!(
        clips.blobs().read(blob(&original)).unwrap().rgba(),
        [1, 22, 33, 255]
    );
    let recalled = clips.promote_on_recall(original.id, 50).unwrap().unwrap();
    assert_eq!(recalled.last_copied_at, 50);
    assert_eq!(recalled.times_copied, 2);
    assert_eq!(recalled.first_copied_at, 10);
    assert_eq!(recalled.source_app, duplicate.source_app);
    assert!(recalled.is_pinned);
    assert_eq!(recalled.payload, original.payload);
    assert_eq!(
        clips
            .delete_all(DeleteAllScope::UnpinnedOnly)
            .unwrap()
            .deleted,
        [latest.id]
    );
    assert_eq!(
        clips.delete_all(DeleteAllScope::All).unwrap().deleted,
        [original.id]
    );
    assert!(clips.blobs().images.is_empty());
}

#[test]
fn image_insert_failure_only_reclaims_blobs_known_to_be_unreferenced() {
    for unknown in [false, true] {
        let repo = MemoryHistory {
            insert_failure: Some(unknown),
            ..MemoryHistory::default()
        };
        let mut clips = ClipboardService::new(repo, MemoryBlobs::default());
        let error = clips
            .ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB)
            .unwrap_err();
        assert!(matches!(
            error,
            IngestError::Insert {
                cleanup_failure: None,
                ..
            }
        ));
        let image_id = BlobId::new("image-1").unwrap();
        assert_eq!(clips.blobs().read(&image_id).is_ok(), unknown);
        assert_eq!(clips.repository().items.len(), usize::from(unknown));
        let retry = clips
            .ingest(event(1, "b.exe", 20), &KEY, IMAGE_LIMIT_MB)
            .unwrap();
        assert!(
            matches!(retry, IngestOutcome::Recorded { item } if item.times_copied == if unknown { 2 } else { 1 })
        );
        assert_eq!(clips.blobs().images.len(), 1);
    }
}

#[test]
fn deletion_only_cleans_after_commit_and_reports_failed_file_cleanup() {
    for fail_delete in [false, true] {
        let repo = MemoryHistory {
            fail_delete,
            ..MemoryHistory::default()
        };
        let blobs = MemoryBlobs {
            fail_delete: !fail_delete,
            ..MemoryBlobs::default()
        };
        let mut clips = ClipboardService::new(repo, blobs);
        let IngestOutcome::Recorded { item } = clips
            .ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB)
            .unwrap()
        else {
            panic!("expected an insert");
        };
        let deletion = clips.delete_item(item.id);
        if fail_delete {
            assert!(deletion.is_err());
            assert!(clips.repository().get(item.id).unwrap().is_some());
        } else {
            let deletion = deletion.unwrap();
            assert_eq!(deletion.deleted, [item.id]);
            assert_eq!(&deletion.cleanup_failures[0].blob_id, blob(&item));
            assert!(clips.repository().get(item.id).unwrap().is_none());
            assert_eq!(clips.delete_item(item.id).unwrap().deleted, []);
        }
        assert!(clips.blobs().read(blob(&item)).is_ok());
    }
}

#[test]
fn skipped_images_and_retention_failures_are_distinct_from_insertion_errors() {
    let blobs = MemoryBlobs {
        encoded_byte_size: Some(2 * 1024 * 1024),
        ..MemoryBlobs::default()
    };
    let mut clips = ClipboardService::new(MemoryHistory::default(), blobs);
    assert!(matches!(
        clips.ingest(event(1, "a.exe", 10), &KEY, 1).unwrap(),
        IngestOutcome::ImageExceedsLimit
    ));
    assert!(clips.repository().items.is_empty());
    let repo = MemoryHistory {
        fail_delete: true,
        ..MemoryHistory::default()
    };
    let mut clips = ClipboardService::new(repo, MemoryBlobs::default());
    let mut text = event(1, "a.exe", 10);
    text.snapshot = ClipboardSnapshot {
        has_unicode_text: true,
        unicode_text: Some("  clipboard text\r\n".into()),
        ..ClipboardSnapshot::default()
    };
    clips
        .ingest(event(1, "a.exe", 5), &KEY, IMAGE_LIMIT_MB)
        .unwrap();
    let IngestOutcome::Recorded { item } = clips.ingest(text, &KEY, IMAGE_LIMIT_MB).unwrap() else {
        panic!("expected text to be recorded");
    };
    assert!(
        clips
            .run_retention(
                RetentionPolicy {
                    retention_days: 0,
                    max_items: 1
                },
                10
            )
            .is_err()
    );
    assert!(
        matches!(clips.repository().get(item.id).unwrap().unwrap().payload, ClipPayload::Text { text, .. } if text == "  clipboard text\r\n")
    );
}

fn snapshot_event(snapshot: ClipboardSnapshot, time: i64) -> ClipboardEvent {
    ClipboardEvent {
        snapshot,
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("app.exe").unwrap(),
            display_name: "App".into(),
            exe_path: None,
            icon_key: None,
        },
        copied_at_ms: time,
    }
}

#[test]
fn ingest_ignores_empty_or_invalid_snapshots_and_handles_missing_ids() {
    let mut clips = ClipboardService::new(MemoryHistory::default(), MemoryBlobs::default());

    for ignored in [
        ClipboardSnapshot::default(),
        ClipboardSnapshot {
            has_unicode_text: true,
            unicode_text: Some("  \r\n\t ".into()),
            ..ClipboardSnapshot::default()
        },
        ClipboardSnapshot {
            has_hdrop: true,
            hdrop_paths: vec![PathBuf::new(), PathBuf::from("bad\0path")],
            ..ClipboardSnapshot::default()
        },
    ] {
        assert!(matches!(
            clips
                .ingest(snapshot_event(ignored, 1), &KEY, IMAGE_LIMIT_MB)
                .unwrap(),
            IngestOutcome::Ignored
        ));
    }
    assert!(clips.repository().items.is_empty());

    let missing = ClipId::new(999).unwrap();
    assert_eq!(clips.toggle_pin(missing).unwrap(), None);
    assert_eq!(clips.promote_on_recall(missing, 50).unwrap(), None);
}

#[test]
fn ingest_records_link_email_color_and_file_payloads() {
    let mut clips = ClipboardService::new(MemoryHistory::default(), MemoryBlobs::default());

    let IngestOutcome::Recorded { item: link } = clips
        .ingest(
            snapshot_event(
                ClipboardSnapshot {
                    has_unicode_text: true,
                    unicode_text: Some("https://example.com/docs".into()),
                    ..ClipboardSnapshot::default()
                },
                10,
            ),
            &KEY,
            IMAGE_LIMIT_MB,
        )
        .unwrap()
    else {
        panic!("expected link");
    };
    assert_eq!(link.content_type, ContentType::Link);
    assert!(matches!(
        link.payload,
        ClipPayload::Link { ref url } if url.as_str() == "https://example.com/docs"
    ));

    let IngestOutcome::Recorded { item: email } = clips
        .ingest(
            snapshot_event(
                ClipboardSnapshot {
                    has_unicode_text: true,
                    unicode_text: Some("dev@example.com".into()),
                    ..ClipboardSnapshot::default()
                },
                20,
            ),
            &KEY,
            IMAGE_LIMIT_MB,
        )
        .unwrap()
    else {
        panic!("expected email");
    };
    assert_eq!(email.content_type, ContentType::Email);
    assert!(matches!(
        email.payload,
        ClipPayload::Email { ref address } if address.as_str() == "dev@example.com"
    ));

    let IngestOutcome::Recorded { item: color } = clips
        .ingest(
            snapshot_event(
                ClipboardSnapshot {
                    has_unicode_text: true,
                    unicode_text: Some("#112233".into()),
                    ..ClipboardSnapshot::default()
                },
                30,
            ),
            &KEY,
            IMAGE_LIMIT_MB,
        )
        .unwrap()
    else {
        panic!("expected color");
    };
    assert_eq!(color.content_type, ContentType::Color);
    assert_eq!(
        color.payload,
        ClipPayload::Color {
            raw: "#112233".into(),
            rgba: [0x11, 0x22, 0x33, 0xff],
        }
    );

    let IngestOutcome::Recorded { item: file } = clips
        .ingest(
            snapshot_event(
                ClipboardSnapshot {
                    has_hdrop: true,
                    hdrop_paths: vec![PathBuf::from(r"C:\docs\report.pdf")],
                    ..ClipboardSnapshot::default()
                },
                40,
            ),
            &KEY,
            IMAGE_LIMIT_MB,
        )
        .unwrap()
    else {
        panic!("expected file");
    };
    assert_eq!(file.content_type, ContentType::File);
    assert_eq!(
        file.payload,
        ClipPayload::File {
            paths: vec![PathBuf::from(r"C:\docs\report.pdf")],
            total_size: None,
        }
    );
    assert_eq!(clips.blobs().writes, 0);
}

#[test]
fn ingest_propagates_history_blob_write_and_rollback_cleanup_errors() {
    let mut history_err = ClipboardService::new(
        MemoryHistory {
            fail_duplicate: true,
            ..MemoryHistory::default()
        },
        MemoryBlobs::default(),
    );
    assert!(matches!(
        history_err.ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB),
        Err(IngestError::History(_))
    ));
    assert_eq!(history_err.blobs().writes, 0);

    let mut blob_err = ClipboardService::new(
        MemoryHistory::default(),
        MemoryBlobs {
            fail_write: true,
            ..MemoryBlobs::default()
        },
    );
    assert!(matches!(
        blob_err.ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB),
        Err(IngestError::BlobWrite(_))
    ));
    assert!(blob_err.repository().items.is_empty());

    let mut rollback_err = ClipboardService::new(
        MemoryHistory {
            insert_failure: Some(false),
            ..MemoryHistory::default()
        },
        MemoryBlobs {
            fail_delete: true,
            ..MemoryBlobs::default()
        },
    );
    let err = rollback_err
        .ingest(event(1, "a.exe", 10), &KEY, IMAGE_LIMIT_MB)
        .unwrap_err();
    match err {
        IngestError::Insert {
            error: InsertError::Uncommitted(_),
            cleanup_failure: Some(failure),
        } => {
            assert_eq!(failure.blob_id, BlobId::new("image-1").unwrap());
        }
        other => panic!("expected Insert rollback cleanup failure, got {other:?}"),
    }
    assert!(rollback_err.repository().items.is_empty());
    assert!(
        rollback_err
            .blobs()
            .read(&BlobId::new("image-1").unwrap())
            .is_ok()
    );
}
