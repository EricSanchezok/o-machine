// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded in-memory black-box ring buffer ([`SessionRecorder`]) for deterministic debugging and
//! `embodied.session.trace` export without adding hot-path disk I/O.

use std::collections::VecDeque;

use crate::contract::SessionTraceEntry;

/// Bounded per-Body ring buffer recording recent Cerebellum ticks and arbitration outcomes.
#[derive(Debug)]
pub(crate) struct SessionRecorder {
    capacity: usize,
    entries: VecDeque<SessionTraceEntry>,
}

impl SessionRecorder {
    /// Creates an empty recorder holding at most `capacity` recent entries.
    #[must_use]
    pub(crate) fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: VecDeque::with_capacity(cap.min(512)),
        }
    }

    /// Appends one trace entry, evicting the oldest entry when full.
    pub(crate) fn record(&mut self, entry: SessionTraceEntry) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Queries chronological trace ticks (`oldest -> newest`), returning
    /// `(entries, latest_step_sequence, has_more)`.
    ///
    /// - When `after_step_sequence` is `None`: returns up to the `limit` most recent entries.
    /// - When `after_step_sequence` is `Some(cursor)`: returns up to `limit` earliest entries with
    ///   `step_sequence > cursor` so streaming clients can advance monotonically without gaps.
    #[must_use]
    pub(crate) fn query(
        &self,
        limit: usize,
        after_step_sequence: Option<u64>,
    ) -> (Vec<SessionTraceEntry>, u64, bool) {
        let latest = self.entries.back().map_or(0, |e| e.step_sequence);
        if let Some(cursor) = after_step_sequence {
            let mut matched = Vec::new();
            let mut has_more = false;
            for entry in &self.entries {
                if entry.step_sequence > cursor {
                    if matched.len() < limit {
                        matched.push(entry.clone());
                    } else {
                        has_more = true;
                        break;
                    }
                }
            }
            (matched, latest, has_more)
        } else {
            let count = limit.min(self.entries.len());
            let start = self.entries.len().saturating_sub(count);
            let has_more = start > 0;
            let entries = self.entries.iter().skip(start).cloned().collect();
            (entries, latest, has_more)
        }
    }

    /// Dynamically resizes ring capacity (trimming oldest entries if shrunk).
    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }
}
