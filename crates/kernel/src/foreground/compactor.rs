// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Post-turn single-flight asynchronous Foreground compactor persisting cursor & summary
//! atomically at `StateStore["kernel:foreground:compaction"]` via `compare_and_set_typed`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::{GenerateRequest, InferCaller};
use crate::runtime::{archive_transcript_budget, format_archive_transcript, select_foreground_cut};
use crate::store::{EventStore, StateStore, Timeline, load_uncompacted_events};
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
                if let Err(err) = compactor
                    .run_once(
                        compactor.min_recent_groups,
                        context_limit,
                        &compactor.shutdown,
                    )
                    .await
                {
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

    /// Runs a synchronous emergency compaction (retaining at least 1 recent `User` group) for
    /// Stage-1 `ContextOverflow` self-healing after draining any in-flight background compaction.
    pub(crate) async fn compact_now(
        &self,
        context_limit: usize,
        cancel: &CancelToken,
    ) -> Result<Option<ForegroundCompaction>> {
        self.drain().await;
        self.run_once(1, context_limit, cancel).await
    }

    /// Awaits any in-flight background compaction task before shutdown.
    pub(crate) async fn drain(&self) {
        let mut set = {
            let mut guard = self.tasks.lock().await;
            std::mem::take(&mut *guard)
        };
        while set.join_next().await.is_some() {}
    }

    async fn run_once(
        &self,
        min_recent_groups: usize,
        context_limit: usize,
        cancel: &CancelToken,
    ) -> Result<Option<ForegroundCompaction>> {
        let current = self.load().await?;
        let prev_cursor = current.as_ref().map_or(0, |c| c.compacted_through_id);
        let prev_summary = current.as_ref().map(|c| c.summary.as_str());

        let events =
            load_uncompacted_events(self.events.as_ref(), Timeline::Foreground, prev_cursor)
                .await?;

        let Some((cut_event_id, cut_len)) = select_foreground_cut(&events, min_recent_groups)
        else {
            return Ok(None);
        };

        let prompt = format_archive_transcript(
            prev_summary,
            &events[..cut_len],
            archive_transcript_budget(context_limit),
        );
        let raw_summary = self
            .infer
            .generate_text(
                GenerateRequest::prompt(
                    "kernel:foreground_compactor",
                    &self.model,
                    FG_COMPACTOR_SYSTEM_PROMPT,
                    prompt,
                ),
                cancel,
            )
            .await?;

        let trimmed = raw_summary.trim();
        if trimmed.is_empty() {
            return Ok(None);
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
            Ok(Some(next))
        } else {
            Ok(None)
        }
    }
}
