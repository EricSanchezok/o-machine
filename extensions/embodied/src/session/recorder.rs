// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded in-memory black-box ring buffer ([`SessionRecorder`]) for deterministic debugging and
//! `embodied.session.trace` export without adding hot-path disk I/O.

use std::collections::VecDeque;

use crate::contract::{
    BodyExecuteStatus, CerebellumTrajectoryRun, HysteresisDecisionKind, SessionTraceEntry,
};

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

    /// Compresses recent executed/held ticks under `directive_revision` within `window_ms` into
    /// chronological run-length summaries (`oldest -> newest`, capped at `max_runs`).
    #[must_use]
    pub(crate) fn recent_trajectory_runs(
        &self,
        directive_revision: u64,
        now_ms: i64,
        window_ms: i64,
        max_runs: usize,
    ) -> Vec<CerebellumTrajectoryRun> {
        if max_runs == 0 {
            return Vec::new();
        }
        let cutoff = now_ms.saturating_sub(window_ms.max(0));
        let mut runs: Vec<(i64, i64, CerebellumTrajectoryRun)> = Vec::new();

        for entry in &self.entries {
            if entry.directive_revision != directive_revision || entry.timestamp_ms < cutoff {
                continue;
            }
            if matches!(
                entry.disposition,
                HysteresisDecisionKind::DroppedStaleRevision
                    | HysteresisDecisionKind::StepFailed
                    | HysteresisDecisionKind::SuppressedByBrainTool
            ) {
                continue;
            }
            let Some(ref action_id) = entry.selected_option_id else {
                continue;
            };
            let status_label = entry.execute_status.map(|status| match status {
                BodyExecuteStatus::Accepted => "accepted".to_owned(),
                BodyExecuteStatus::Deferred => "deferred".to_owned(),
                BodyExecuteStatus::StaleDropped => "stale_dropped".to_owned(),
                BodyExecuteStatus::SafetyRejected => "safety_rejected".to_owned(),
            });

            if let Some((_, last_ts, last_run)) = runs.last_mut()
                && last_run.action_id == *action_id
                && last_run.axis_choices == entry.axis_choices
            {
                *last_ts = entry.timestamp_ms;
                last_run.tick_count = last_run.tick_count.saturating_add(1);
                if status_label.is_some() {
                    last_run.last_status = status_label;
                }
            } else {
                runs.push((
                    entry.timestamp_ms,
                    entry.timestamp_ms,
                    CerebellumTrajectoryRun {
                        action_id: action_id.clone(),
                        axis_choices: entry.axis_choices.clone(),
                        tick_count: 1,
                        span_ms: 0,
                        ended_age_ms: 0,
                        last_status: status_label,
                    },
                ));
            }
        }

        let start = runs.len().saturating_sub(max_runs);
        runs.into_iter()
            .skip(start)
            .map(|(first_ts, last_ts, mut run)| {
                run.span_ms = u64::try_from(last_ts.saturating_sub(first_ts)).unwrap_or(0);
                run.ended_age_ms = u64::try_from(now_ms.saturating_sub(last_ts)).unwrap_or(0);
                run
            })
            .collect()
    }
}
