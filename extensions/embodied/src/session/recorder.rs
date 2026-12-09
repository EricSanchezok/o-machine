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

    /// Returns up to `limit` most recent entries in chronological order (oldest -> newest).
    #[must_use]
    pub(crate) fn recent(&self, limit: usize) -> Vec<SessionTraceEntry> {
        let count = limit.min(self.entries.len());
        let start = self.entries.len().saturating_sub(count);
        self.entries.iter().skip(start).cloned().collect()
    }

    /// Dynamically resizes ring capacity (trimming oldest entries if shrunk).
    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }
}
