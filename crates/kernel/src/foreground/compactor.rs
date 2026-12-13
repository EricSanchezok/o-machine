// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-flight Foreground compactor persisting cursor & summary atomically at
//! `StateStore["kernel:foreground:compaction"]` via `compare_and_set_typed`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use proto::ModelSlot;
use proto::event::Event;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::Result;
use crate::oracle::{GenerateRequest, InferCaller};
use crate::runtime::{
    LiveConfig, archive_transcript_budget, exceeds_compaction_watermark, format_archive_transcript,
    select_foreground_cut,
};
use crate::store::{EventStore, StateStore, Timeline, load_uncompacted_events};
use crate::telemetry::{Telemetry, TelemetryEntry};

/// Reserved `StateStore` key storing [`ForegroundCompaction`].
pub const FOREGROUND_COMPACTION_KEY: &str = "kernel:foreground:compaction";

const FOREGROUND_COMPACTOR_SYSTEM_PROMPT: &str =
    include_str!("../../prompts/foreground_compactor_system.md").trim_ascii();

/// Durable compaction cursor and rolling summary for `Timeline::Foreground`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundCompaction {
    /// Highest `Event::id` on `Timeline::Foreground` folded into `summary` (`0` = none).
    pub compacted_through_id: u64,
    /// Rolling summary text.
    pub summary: String,
}

#[derive(Clone, Copy)]
enum CompactionCut {
    KeepRecentGroups(usize),
    ThroughEvent(u64),
}

struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct ForegroundCompactorInit {
    pub(crate) live_config: Arc<LiveConfig>,
    pub(crate) infer: InferCaller,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shutdown: CancelToken,
}

/// Non-blocking single-flight background and Turn-boundary manual compactor for `Timeline::Foreground`.
pub(crate) struct ForegroundCompactor {
    live_config: Arc<LiveConfig>,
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
            live_config: init.live_config,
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
    pub(crate) fn maybe_spawn(self: &Arc<Self>, used_tokens: u64, max_context_tokens: usize) {
        let cfg = self.live_config.snapshot();
        if self.shutdown.is_cancelled()
            || !exceeds_compaction_watermark(
                used_tokens,
                max_context_tokens,
                cfg.foreground_compaction_watermark_pct,
            )
        {
            return;
        }
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return;
        }

        let compactor = Arc::clone(self);
        let guard = InFlightGuard(Arc::clone(&self.in_flight));
        let min_recent_groups = cfg.foreground_min_recent_groups;
        // History compaction intentionally discards reasoning effort per ADR 0021.
        let (default_model, _) = cfg.resolve_slot(ModelSlot::Default);
        let model = default_model.to_owned();
        let mut set = self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while set.try_join_next().is_some() {}
        set.spawn(async move {
            let _guard = guard;
            if let Err(err) = compactor
                .run_once(
                    &model,
                    CompactionCut::KeepRecentGroups(min_recent_groups),
                    max_context_tokens,
                    None,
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

    /// Runs a synchronous emergency compaction folding all committed history up to the active
    /// trajectory's pinned `through_event_id` for Stage-1 `ContextOverflow` self-healing (safe
    /// because the live turn resides in memory inside `SpeculativeTrajectory`), returning the
    /// updated compaction checkpoint alongside any surviving uncompacted events.
    pub(crate) async fn compact_now(
        &self,
        model: &str,
        max_context_tokens: usize,
        through_event_id: u64,
        cancel: &CancelToken,
    ) -> Result<Option<(ForegroundCompaction, Vec<Event>)>> {
        self.drain().await;
        self.run_once(
            model,
            CompactionCut::ThroughEvent(through_event_id),
            max_context_tokens,
            None,
            cancel,
        )
        .await
    }

    /// Runs a synchronous compaction (retaining at least `min_recent_groups` recent `User` groups
    /// and honoring optional caller focus `instructions`) after draining any in-flight background
    /// compaction task.
    pub(crate) async fn compact_manual(
        &self,
        model: &str,
        max_context_tokens: usize,
        min_recent_groups: usize,
        instructions: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Option<(ForegroundCompaction, Vec<Event>)>> {
        self.drain().await;
        self.run_once(
            model,
            CompactionCut::KeepRecentGroups(min_recent_groups.max(1)),
            max_context_tokens,
            instructions,
            cancel,
        )
        .await
    }

    /// Awaits any in-flight background compaction task before shutdown.
    pub(crate) async fn drain(&self) {
        let mut set = {
            let mut guard = self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        while set.join_next().await.is_some() {}
    }

    async fn run_once(
        &self,
        model: &str,
        cut: CompactionCut,
        max_context_tokens: usize,
        instructions: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Option<(ForegroundCompaction, Vec<Event>)>> {
        let current = self.load().await?;
        let prev_cursor = current.as_ref().map_or(0, |c| c.compacted_through_id);
        let prev_summary = current.as_ref().map(|c| c.summary.as_str());

        let through_event_id = match cut {
            CompactionCut::KeepRecentGroups(_) => None,
            CompactionCut::ThroughEvent(id) => Some(id),
        };
        let events = load_uncompacted_events(
            self.events.as_ref(),
            Timeline::Foreground,
            prev_cursor,
            through_event_id,
        )
        .await?;

        let Some((cut_event_id, cut_len)) = (match cut {
            CompactionCut::KeepRecentGroups(keep) => select_foreground_cut(&events, keep),
            CompactionCut::ThroughEvent(_) => events.last().map(|last| (last.id, events.len())),
        }) else {
            return Ok(None);
        };

        let prompt = format_archive_transcript(
            prev_summary,
            &events[..cut_len],
            archive_transcript_budget(max_context_tokens),
            instructions,
        );
        let raw_summary = self
            .infer
            .generate_text(
                GenerateRequest::prompt(
                    "kernel:foreground_compactor",
                    model,
                    FOREGROUND_COMPACTOR_SYSTEM_PROMPT,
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
            Ok(Some((next, events[cut_len..].to_vec())))
        } else {
            Ok(None)
        }
    }
}
