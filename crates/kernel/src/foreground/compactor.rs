// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Post-turn single-flight asynchronous Foreground compactor persisting cursor & summary
//! atomically at `StateStore["kernel:foreground:compaction"]` via `compare_and_set_typed`.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use proto::event::{Event, EventKind, Part};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::{GenerateRequest, InferCaller};
use crate::runtime::select_foreground_cut;
use crate::store::{EventStore, StateStore, Timeline};
use crate::telemetry::{Telemetry, TelemetryEntry};

/// Reserved `StateStore` key storing [`ForegroundCompaction`].
pub const FOREGROUND_COMPACTION_KEY: &str = "kernel:foreground:compaction";

const FG_COMPACTOR_SYSTEM_PROMPT: &str = "\
Summarize the archived Foreground timeline conversation concisely and factually.
Preserve user preferences, active multi-thread contexts, key Bot IDs/outcomes, channel identifiers, and unresolved topics.
Output plain Markdown summary text only.";

/// Durable compaction cursor and rolling summary for `Timeline::Foreground`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundCompaction {
    /// Highest `Event::id` on `Timeline::Foreground` folded into `summary` (`0` = none).
    pub compacted_through_id: u64,
    /// Rolling summary text.
    pub summary: String,
}

struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct ForegroundCompactorInit {
    pub(crate) model: String,
    pub(crate) watermark_pct: u8,
    pub(crate) min_recent_groups: usize,
    pub(crate) history_scan_limit: usize,
    pub(crate) infer: InferCaller,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shutdown: CancelToken,
}

/// Non-blocking single-flight background compactor for `Timeline::Foreground`.
pub(crate) struct ForegroundCompactor {
    model: String,
    watermark_pct: u8,
    min_recent_groups: usize,
    history_scan_limit: usize,
    infer: InferCaller,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    telemetry: Arc<dyn Telemetry>,
    clock: Arc<dyn Clock>,
    shutdown: CancelToken,
    in_flight: Arc<AtomicBool>,
    tasks: Mutex<JoinSet<()>>,
}

impl ForegroundCompactor {
    pub(crate) fn new(init: ForegroundCompactorInit) -> Self {
        Self {
            model: init.model,
            watermark_pct: init.watermark_pct,
            min_recent_groups: init.min_recent_groups,
            history_scan_limit: init.history_scan_limit,
            infer: init.infer,
            events: init.events,
            state: init.state,
            telemetry: init.telemetry,
            clock: init.clock,
            shutdown: init.shutdown,
            in_flight: Arc::new(AtomicBool::new(false)),
            tasks: Mutex::new(JoinSet::new()),
        }
    }

    /// Reads the current [`ForegroundCompaction`] checkpoint from `StateStore`.
    pub(crate) async fn load(&self) -> Result<Option<ForegroundCompaction>> {
        self.state.get_typed(FOREGROUND_COMPACTION_KEY).await
    }

    /// Spawns a single-flight background compaction run if `used_tokens` crossed the soft watermark.
    pub(crate) fn maybe_spawn(self: &Arc<Self>, used_tokens: u64, context_limit: usize) {
        if self.watermark_pct == 0 || context_limit == 0 || self.shutdown.is_cancelled() {
            return;
        }
        let threshold = (context_limit as u64).saturating_mul(u64::from(self.watermark_pct)) / 100;
        if threshold == 0 || used_tokens < threshold {
            return;
        }
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return;
        }

        let compactor = Arc::clone(self);
        let guard = InFlightGuard(Arc::clone(&self.in_flight));
        if let Ok(mut set) = self.tasks.try_lock() {
            while set.try_join_next().is_some() {}
            set.spawn(async move {
                let _guard = guard;
                if let Err(err) = compactor.run_once().await {
                    compactor.telemetry.record(TelemetryEntry::Trace {
                        kind: "foreground.compaction_error".to_owned(),
                        payload: json!({
                            "code": err.code(),
                            "message": err.to_string(),
                        }),
                        created_at: compactor.clock.now_ms(),
                    });
                }
            });
        }
    }

    /// Awaits any in-flight background compaction task before shutdown.
    pub(crate) async fn drain(&self) {
        let mut set = {
            let mut guard = self.tasks.lock().await;
            std::mem::take(&mut *guard)
        };
        while set.join_next().await.is_some() {}
    }

    async fn run_once(&self) -> Result<bool> {
        let current = self.load().await?;
        let prev_cursor = current.as_ref().map_or(0, |c| c.compacted_through_id);
        let prev_summary = current.as_ref().map(|c| c.summary.as_str());

        let events = self
            .events
            .list_since(
                Timeline::Foreground,
                prev_cursor,
                self.history_scan_limit.max(16),
            )
            .await?;

        let Some((cut_event_id, cut_len)) = select_foreground_cut(&events, self.min_recent_groups)
        else {
            return Ok(false);
        };

        let prompt = format_fg_archive_prompt(prev_summary, &events[..cut_len]);
        let raw_summary = self
            .infer
            .generate_text(
                GenerateRequest::prompt(
                    "kernel:foreground_compactor",
                    &self.model,
                    FG_COMPACTOR_SYSTEM_PROMPT,
                    prompt,
                ),
                &self.shutdown,
            )
            .await?;

        let trimmed = raw_summary.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }

        let next = ForegroundCompaction {
            compacted_through_id: cut_event_id,
            summary: trimmed.to_owned(),
        };
        let applied = self
            .state
            .compare_and_set_typed(FOREGROUND_COMPACTION_KEY, current.as_ref(), &next)
            .await?;

        if applied {
            self.telemetry.record(TelemetryEntry::Trace {
                kind: "foreground.compacted".to_owned(),
                payload: json!({
                    "previous_cursor": prev_cursor,
                    "compacted_through_id": cut_event_id,
                    "archived_events": cut_len,
                }),
                created_at: self.clock.now_ms(),
            });
        }
        Ok(applied)
    }
}

fn format_fg_archive_prompt(prev_summary: Option<&str>, events: &[Event]) -> String {
    let mut buf = String::new();
    if let Some(prev) = prev_summary.filter(|s| !s.is_empty()) {
        let _ = writeln!(buf, "<previous_summary>\n{prev}\n</previous_summary>\n");
    }
    buf.push_str("<events_to_archive>\n");
    for ev in events {
        match &ev.kind {
            EventKind::User { parts } => {
                let _ = writeln!(buf, "[User #{}] {}", ev.id, join_text_preview(parts));
            }
            EventKind::Assistant(turn) => {
                let calls: Vec<&str> = turn.calls.iter().map(|c| c.name.as_str()).collect();
                let _ = writeln!(
                    buf,
                    "[Assistant #{} calls={:?}] {}",
                    ev.id,
                    calls,
                    join_text_preview(&turn.parts)
                );
            }
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => {
                let _ = writeln!(
                    buf,
                    "[Result #{} call={call_id} err={is_error}] {}",
                    ev.id,
                    join_text_preview(parts)
                );
            }
        }
    }
    buf.push_str("</events_to_archive>");
    buf
}

fn join_text_preview(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text { text } => {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(text);
            }
            Part::Blob { id, mime, .. } => {
                let _ = write!(out, "[blob {id} {mime}]");
            }
            Part::Data { kind, .. } => {
                let _ = write!(out, "[data {kind}]");
            }
        }
    }
    if out.len() > 2048 {
        let end = out.floor_char_boundary(2048);
        out.truncate(end);
        out.push_str("...[truncated]");
    }
    out
}
