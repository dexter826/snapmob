use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use chrono::{Local, NaiveDate};
use snapmob_core::{
    domain::{
        BlobId, ClipId, ClipItem, ClipPayload, ContentType, LinkPreviewScope, TypeFilter,
        classify_link_preview_scope, extract_host_lowercase,
    },
    services::SearchIndex,
};

use super::protocol::{ClipListEntry, ListRow};

pub(super) const DEFAULT_RETENTION_DELAY: Duration = Duration::from_secs(2);
pub(super) const DEFAULT_RETENTION_BURST_CAP: usize = 32;

/// Coalesces retention work after clipboard writes into a trailing deadline or burst cap.
#[derive(Debug)]
pub(super) struct RetentionScheduler {
    dirty: bool,
    writes_since_flush: usize,
    deadline: Option<Instant>,
    delay: Duration,
    burst_cap: usize,
}

impl RetentionScheduler {
    pub(super) const fn new(delay: Duration, burst_cap: usize) -> Self {
        Self {
            dirty: false,
            writes_since_flush: 0,
            deadline: None,
            delay,
            burst_cap,
        }
    }

    /// Records a write and returns `true` if the burst cap requires an immediate flush.
    pub(super) fn record_write(&mut self, now: Instant) -> bool {
        self.dirty = true;
        self.writes_since_flush = self.writes_since_flush.saturating_add(1);
        if self.writes_since_flush >= self.burst_cap {
            self.deadline = None;
            true
        } else {
            self.deadline = Some(now + self.delay);
            false
        }
    }

    pub(super) fn mark_flushed(&mut self) {
        self.dirty = false;
        self.writes_since_flush = 0;
        self.deadline = None;
    }

    pub(super) fn reschedule_after(&mut self, now: Instant, delay: Duration) {
        self.dirty = true;
        self.deadline = Some(now + delay);
    }

    pub(super) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) fn time_until_deadline(&self, now: Instant) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }
}

/// In-memory search index plus O(1) indexed-item count and cached row media metadata.
#[derive(Default)]
pub(super) struct IndexedCatalog {
    index: SearchIndex,
    color_swatches: HashMap<ClipId, [u8; 4]>,
    image_blobs: HashMap<ClipId, BlobId>,
    link_meta: HashMap<ClipId, (Option<String>, bool)>,
}

impl IndexedCatalog {
    pub(super) fn upsert(&mut self, item: &ClipItem) {
        self.index.upsert(item);
        match &item.payload {
            ClipPayload::Color(color) => {
                self.color_swatches.insert(item.id, color.rgba());
                self.image_blobs.remove(&item.id);
                self.link_meta.remove(&item.id);
            }
            ClipPayload::Image { blob_id, .. } => {
                self.image_blobs.insert(item.id, blob_id.clone());
                self.color_swatches.remove(&item.id);
                self.link_meta.remove(&item.id);
            }
            ClipPayload::Link { url } => {
                let host = extract_host_lowercase(url);
                let can_fetch_favicon =
                    host.is_some() && classify_link_preview_scope(url) != LinkPreviewScope::Blocked;
                self.link_meta.insert(item.id, (host, can_fetch_favicon));
                self.color_swatches.remove(&item.id);
                self.image_blobs.remove(&item.id);
            }
            _ => {
                self.color_swatches.remove(&item.id);
                self.image_blobs.remove(&item.id);
                self.link_meta.remove(&item.id);
            }
        }
    }

    pub(super) fn remove(&mut self, id: ClipId) {
        self.index.remove(id);
        self.color_swatches.remove(&id);
        self.image_blobs.remove(&id);
        self.link_meta.remove(&id);
    }

    pub(super) fn total_items(&self) -> usize {
        self.index.len()
    }

    /// Runs ONE authenticated visit pass to rebuild the index, row metadata, and
    /// collect all referenced `BlobId`s atomically.
    pub(super) fn rebuild_from_visit<E>(
        &mut self,
        visit: impl FnOnce(&mut dyn FnMut(&ClipItem)) -> Result<(), E>,
    ) -> Result<HashSet<BlobId>, E> {
        let mut next = Self::default();
        let mut referenced_blobs = HashSet::new();

        visit(&mut |item| {
            next.upsert(item);
            if let ClipPayload::Image { blob_id, .. } = &item.payload {
                referenced_blobs.insert(blob_id.clone());
            }
        })?;

        *self = next;
        Ok(referenced_blobs)
    }

    pub(super) fn query_rows(&mut self, query: &str, filter: TypeFilter) -> Vec<ListRow> {
        self.query_rows_on(query, filter, Local::now().date_naive())
    }

    pub(super) fn query_rows_on(
        &mut self,
        query: &str,
        filter: TypeFilter,
        today: NaiveDate,
    ) -> Vec<ListRow> {
        let sections = self.index.query(query, filter, today);
        let capacity = sections
            .iter()
            .filter(|section| !section.ids.is_empty())
            .map(|section| section.ids.len() + 1)
            .sum();
        let mut rows = Vec::with_capacity(capacity);
        for section in sections {
            if section.ids.is_empty() {
                continue;
            }
            rows.push(ListRow::SectionHeader(section.kind));
            for id in section.ids {
                if let Some(row) = self.index.row(id) {
                    let snippet = if row.content_type == ContentType::Image {
                        format!("Image {}", row.snippet)
                    } else {
                        row.snippet.clone()
                    };
                    let (link_host, can_fetch_favicon) = self
                        .link_meta
                        .get(&id)
                        .map_or((None, false), |(host, can_fetch)| {
                            (host.clone(), *can_fetch)
                        });
                    rows.push(ListRow::Entry(ClipListEntry {
                        id,
                        content_type: row.content_type,
                        snippet,
                        is_pinned: row.is_pinned,
                        color_rgba: self.color_swatches.get(&id).copied(),
                        image_blob_id: self.image_blobs.get(&id).cloned(),
                        link_host,
                        can_fetch_favicon,
                    }));
                }
            }
        }
        rows
    }
}
