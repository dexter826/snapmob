use std::cmp::Reverse;

use crate::domain::ClipId;
use crate::ports::RetentionEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub retention_days: u32,
    pub max_items: u32,
}

impl RetentionPolicy {
    #[must_use]
    pub fn evaluate(&self, entries: &[RetentionEntry], now_ms: i64) -> Vec<ClipId> {
        const DAY_MS: i64 = 86_400_000;
        let cutoff = now_ms.saturating_sub(i64::from(self.retention_days) * DAY_MS);
        let mut pinned = 0;
        let mut expired = Vec::new();
        let mut eligible = Vec::new();
        for entry in entries {
            if entry.is_pinned {
                pinned += 1;
            } else if self.retention_days != 0 && entry.last_copied_at < cutoff {
                expired.push(entry.id);
            } else {
                eligible.push(entry);
            }
        }
        let keep = (self.max_items as usize).saturating_sub(pinned);
        if eligible.len() > keep {
            eligible
                .sort_unstable_by_key(|entry| Reverse((entry.last_copied_at, entry.id.value())));
            expired.extend(eligible[keep..].iter().rev().map(|entry| entry.id));
        }
        expired
    }
}
