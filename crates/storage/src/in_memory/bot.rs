// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM [`BotStore`] enforcing `Closed` archival guards, monotonic anchor/compaction updates,
//! `Running`-first roster ordering, and `(updated_at DESC, id DESC)` keyset pagination.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;

use async_trait::async_trait;
use kernel::store::{
    BotAnchor, BotCursor, BotPage, BotPatch, BotQuery, BotRecord, BotStatus, BotStore, BotSummary,
};
use kernel::telemetry::Usage;
use kernel::{KernelError, StoreErrorKind};
use proto::BotId;

use super::{read_lock, write_lock};

/// Pure-RAM, concurrency-safe implementation of [`BotStore`].
#[derive(Default)]
pub struct InMemoryBotStore {
    records: RwLock<HashMap<BotId, BotRecord>>,
}

impl InMemoryBotStore {
    /// Creates an empty [`InMemoryBotStore`].
    pub fn new() -> Self {
        Self::default()
    }

    fn matches_keyword(record: &BotRecord, needle_lower: &str) -> bool {
        record.name.to_lowercase().contains(needle_lower)
            || record.role.to_lowercase().contains(needle_lower)
            || record
                .status_note
                .as_deref()
                .is_some_and(|note| note.to_lowercase().contains(needle_lower))
    }
}

impl fmt::Debug for InMemoryBotStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let map = read_lock(&self.records);
        f.debug_struct("InMemoryBotStore")
            .field("count", &map.len())
            .finish()
    }
}

#[async_trait]
impl BotStore for InMemoryBotStore {
    async fn get(&self, id: &BotId) -> kernel::Result<Option<BotRecord>> {
        Ok(read_lock(&self.records).get(id).cloned())
    }

    async fn create(&self, record: &BotRecord) -> kernel::Result<()> {
        let mut map = write_lock(&self.records);
        if map.contains_key(&record.id) {
            return Err(KernelError::store(
                StoreErrorKind::Conflict,
                format!("bot '{}' already exists", record.id),
            ));
        }
        map.insert(record.id.clone(), record.clone());
        Ok(())
    }

    async fn update_status(
        &self,
        id: &BotId,
        status: BotStatus,
        status_note: Option<&str>,
        updated_at: i64,
    ) -> kernel::Result<()> {
        let mut map = write_lock(&self.records);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            if status.is_closed() {
                rec.updated_at = rec.updated_at.max(updated_at);
                return Ok(());
            }
            return Err(KernelError::BotClosed(id.clone()));
        }
        rec.status = status;
        if let Some(note) = status_note {
            rec.status_note = Some(note.to_owned());
        }
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(())
    }

    async fn update_status_note(
        &self,
        id: &BotId,
        expected_status: BotStatus,
        expected_note: &str,
        new_note: &str,
    ) -> kernel::Result<bool> {
        let mut map = write_lock(&self.records);
        let Some(rec) = map.get_mut(id) else {
            return Ok(false);
        };
        if rec.status != expected_status || rec.status_note.as_deref() != Some(expected_note) {
            return Ok(false);
        }
        rec.status_note = Some(new_note.to_owned());
        Ok(true)
    }

    async fn patch(
        &self,
        id: &BotId,
        patch: &BotPatch,
        updated_at: i64,
    ) -> kernel::Result<BotRecord> {
        let mut map = write_lock(&self.records);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            return Err(KernelError::BotClosed(id.clone()));
        }
        rec.apply_patch(patch, updated_at)
            .map_err(KernelError::InvalidArgument)?;
        Ok(rec.clone())
    }

    async fn update_anchor(
        &self,
        id: &BotId,
        anchor: &BotAnchor,
        updated_at: i64,
    ) -> kernel::Result<()> {
        let mut map = write_lock(&self.records);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec
            .anchor
            .as_ref()
            .is_none_or(|cur| anchor.event_id >= cur.event_id)
        {
            rec.anchor = Some(anchor.clone());
            rec.updated_at = rec.updated_at.max(updated_at);
        }
        Ok(())
    }

    async fn update_compaction(
        &self,
        id: &BotId,
        compacted_through_id: u64,
        compacted_summary: &str,
        updated_at: i64,
    ) -> kernel::Result<bool> {
        let mut map = write_lock(&self.records);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        if rec.status.is_closed() {
            return Err(KernelError::BotClosed(id.clone()));
        }
        if compacted_through_id <= rec.compacted_through_id {
            return Ok(false);
        }
        rec.compacted_through_id = compacted_through_id;
        rec.compacted_summary = Some(compacted_summary.to_owned());
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(true)
    }

    async fn record_usage(&self, id: &BotId, usage: &Usage, updated_at: i64) -> kernel::Result<()> {
        let mut map = write_lock(&self.records);
        let rec = map
            .get_mut(id)
            .ok_or_else(|| KernelError::BotNotFound(id.clone()))?;
        rec.total_usage.accumulate(usage);
        rec.updated_at = rec.updated_at.max(updated_at);
        Ok(())
    }

    async fn list_roster(&self, limit: usize) -> kernel::Result<Vec<BotSummary>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let map = read_lock(&self.records);
        let mut items: Vec<BotSummary> = map
            .values()
            .filter(|rec| !rec.status.is_closed() && rec.policy.in_roster)
            .map(BotSummary::from)
            .collect();
        items.sort_by_key(|summary| {
            (
                !summary.status.is_running(),
                Reverse(summary.updated_at),
                Reverse(summary.id.clone()),
            )
        });
        items.truncate(limit);
        Ok(items)
    }

    async fn query(&self, query: &BotQuery) -> kernel::Result<BotPage> {
        if query.limit == 0 {
            return Ok(BotPage {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let map = read_lock(&self.records);
        let needle = query.keyword.as_deref().map(str::to_lowercase);
        let mut matched: Vec<BotSummary> = map
            .values()
            .filter(|rec| query.status.is_none_or(|want| rec.status == want))
            .filter(|rec| {
                query
                    .owner
                    .as_ref()
                    .is_none_or(|want| rec.owner.as_ref() == Some(want))
            })
            .filter(|rec| {
                query
                    .in_roster
                    .is_none_or(|want| rec.policy.in_roster == want)
            })
            .filter(|rec| {
                query
                    .labels
                    .iter()
                    .all(|(k, v)| rec.labels.get(k) == Some(v))
            })
            .filter(|rec| {
                needle
                    .as_deref()
                    .is_none_or(|kw| Self::matches_keyword(rec, kw))
            })
            .filter(|rec| {
                query.cursor.as_ref().is_none_or(|cur| {
                    (rec.updated_at, rec.id.as_str()) < (cur.updated_at, cur.id.as_str())
                })
            })
            .map(BotSummary::from)
            .collect();

        matched.sort_by_key(|summary| (Reverse(summary.updated_at), Reverse(summary.id.clone())));
        let has_more = matched.len() > query.limit;
        if has_more {
            matched.truncate(query.limit);
        }
        let next_cursor = if has_more {
            matched.last().map(|last| BotCursor {
                updated_at: last.updated_at,
                id: last.id.clone(),
            })
        } else {
            None
        };
        Ok(BotPage {
            items: matched,
            next_cursor,
        })
    }
}
