// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Singleton Foreground mind driver running on `runtime::PriorityInbox` + `runtime::run_turn`,
//! emitting orthogonal `StreamFrame` live telemetry, and triggering async compaction.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use proto::Actor;
use proto::SourceId;
use proto::capability::CapabilityCall;
use proto::event::{Event, EventKind, Part, Source, StreamFrame};
use proto::signal::Signal;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::{
    BatchDeps, Caller, CapabilityRegistry, ExecutionMode, ResourceAccess, RunBudget, StagedAction,
    execute_staged_action,
};
use crate::clock::Clock;
use crate::error::{KernelError, Result, StoreErrorKind};
use crate::foreground::compactor::ForegroundCompactor;
use crate::foreground::context::{
    ForegroundContextBuild, ForegroundItemsProjection, build_foreground_context,
    capture_foreground_snapshot, project_foreground_items,
};
use crate::foreground::trajectory::SpeculativeTrajectory;
use crate::hook::HookRegistry;
use crate::oracle::{Context, InferCaller, InferDelta, ModelSpec, Oracle};
use crate::runtime::{
    BarrierDecision, Envelope, LiveConfig, LiveConfigSnapshot, PriorityInbox, TurnDeps, TurnHost,
    TurnOutcome, TurnSurface, run_turn,
};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::{
    BlobStore, EventStore, ForegroundCommitOutcome, StateStore, pending_channel_key,
    pin_event_blobs,
};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};
use serde_json::json;

struct ForegroundBusyGuard<'a>(&'a RuntimeMetrics);

impl<'a> ForegroundBusyGuard<'a> {
    fn acquire(metrics: &'a RuntimeMetrics) -> Self {
        metrics.set_foreground_busy(true);
        Self(metrics)
    }
}

impl Drop for ForegroundBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.set_foreground_busy(false);
    }
}

/// RAII guard unregistering an active Foreground turn from [`ForegroundDataPlane`] on drop.
pub(crate) struct ForegroundTurnGuard {
    on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl ForegroundTurnGuard {
    pub(crate) fn new(on_drop: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }
}

impl Drop for ForegroundTurnGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.on_drop.take() {
            cleanup();
        }
    }
}

/// Narrow Data Plane port consumed by [`ForegroundDriver`] so `foreground` stays strictly acyclic
/// below `gateway`.
pub(crate) trait ForegroundDataPlane: Send + Sync {
    /// Registers the active Foreground turn's abort token and triggering sources.
    fn register_foreground_turn(
        &self,
        turn_abort: CancelToken,
        trigger_sources: Vec<Option<SourceId>>,
    ) -> ForegroundTurnGuard;

    /// Broadcasts one live `StreamFrame` to active Data sessions and `SignalBus`.
    fn broadcast_stream(&self, turn_id: u64, frame: &StreamFrame);

    /// Returns an `O(1)` snapshot of currently connected Data Plane channel sources.
    fn active_sources(&self) -> Arc<[Source]>;
}

pub(crate) struct ForegroundDriverInit {
    pub(crate) live_config: Arc<LiveConfig>,
    pub(crate) hooks: Arc<HookRegistry>,
    pub(crate) signals: Arc<SignalBus>,
    pub(crate) inbox: Arc<PriorityInbox>,
    pub(crate) tape_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) compactor: Arc<ForegroundCompactor>,
    pub(crate) data_plane: Arc<dyn ForegroundDataPlane>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) skills: Arc<SkillRegistry>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) infer: InferCaller,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) shutdown: CancelToken,
}

/// Singleton Foreground mind runner.
pub(crate) struct ForegroundDriver {
    live_config: Arc<LiveConfig>,
    hooks: Arc<HookRegistry>,
    signals: Arc<SignalBus>,
    inbox: Arc<PriorityInbox>,
    tape_lock: Arc<tokio::sync::Mutex<()>>,
    compactor: Arc<ForegroundCompactor>,
    data_plane: Arc<dyn ForegroundDataPlane>,
    bots: Arc<BotPool>,
    capabilities: Arc<CapabilityRegistry>,
    skills: Arc<SkillRegistry>,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    infer: InferCaller,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    clock: Arc<dyn Clock>,
    shutdown: CancelToken,
    turn_seq: AtomicU64,
    media_pruned_through_id: AtomicU64,
}

impl ForegroundDriver {
    pub(crate) fn new(init: ForegroundDriverInit) -> Self {
        Self {
            live_config: init.live_config,
            hooks: init.hooks,
            signals: init.signals,
            inbox: init.inbox,
            tape_lock: init.tape_lock,
            compactor: init.compactor,
            data_plane: init.data_plane,
            bots: init.bots,
            capabilities: init.capabilities,
            skills: init.skills,
            events: init.events,
            state: init.state,
            blobs: init.blobs,
            oracle: init.oracle,
            infer: init.infer,
            telemetry: init.telemetry,
            metrics: init.metrics,
            clock: init.clock,
            shutdown: init.shutdown,
            turn_seq: AtomicU64::new(1),
            media_pruned_through_id: AtomicU64::new(0),
        }
    }

    /// Awaits the next non-empty batch in `foreground_inbox` and executes one complete Foreground turn.
    pub(crate) async fn step(&self) -> Result<Option<Event>> {
        let initial_envelopes = self.inbox.wait_and_drain(&self.shutdown).await?;
        let _busy = ForegroundBusyGuard::acquire(&self.metrics);

        let turn_id = self.turn_seq.fetch_add(1, Ordering::Relaxed);
        let turn_abort = self.shutdown.child();
        let trigger_sources: Vec<Option<proto::SourceId>> = initial_envelopes
            .iter()
            .map(|env| env.source.as_ref().map(|s| s.id.clone()))
            .collect();
        let _foreground_abort_guard = self
            .data_plane
            .register_foreground_turn(turn_abort.clone(), trigger_sources);

        let cfg = self.live_config.snapshot();
        let turn_result = {
            let Some(_tape_guard) = self
                .shutdown
                .run_until_cancelled(self.tape_lock.lock())
                .await
            else {
                return Err(KernelError::Cancelled);
            };
            self.execute_turn(turn_id, initial_envelopes, &cfg, &turn_abort)
                .await
        };
        match turn_result {
            Ok((TurnOutcome::Completed { final_event }, last_used_tokens, max_context_tokens)) => {
                let final_event_id = final_event.as_ref().map(|e| e.id);
                self.data_plane.broadcast_stream(
                    turn_id,
                    &StreamFrame::End {
                        event_id: final_event_id,
                    },
                );
                self.signals.publish(Signal::TurnFinished {
                    actor: Actor::Foreground,
                    turn_id,
                    aborted: false,
                    final_event_id,
                });
                self.compactor
                    .maybe_spawn(last_used_tokens, max_context_tokens);
                Ok(final_event)
            }
            Ok((TurnOutcome::Aborted { partial_event }, _, _)) => {
                let final_event_id = partial_event.as_ref().map(|e| e.id);
                self.data_plane.broadcast_stream(
                    turn_id,
                    &StreamFrame::End {
                        event_id: final_event_id,
                    },
                );
                self.signals.publish(Signal::TurnFinished {
                    actor: Actor::Foreground,
                    turn_id,
                    aborted: true,
                    final_event_id,
                });
                Ok(partial_event)
            }
            Ok((TurnOutcome::NeedsRebase, _, _)) | Err(KernelError::Cancelled) => {
                self.data_plane
                    .broadcast_stream(turn_id, &StreamFrame::End { event_id: None });
                self.signals.publish(Signal::TurnFinished {
                    actor: Actor::Foreground,
                    turn_id,
                    aborted: true,
                    final_event_id: None,
                });
                Ok(None)
            }
            Err(err) => {
                self.data_plane.broadcast_stream(
                    turn_id,
                    &StreamFrame::Error {
                        code: err.code().to_owned(),
                        message: err.to_string(),
                        retryable: err.is_retryable(),
                    },
                );
                self.data_plane
                    .broadcast_stream(turn_id, &StreamFrame::End { event_id: None });
                Err(err)
            }
        }
    }

    async fn execute_turn(
        &self,
        turn_id: u64,
        initial_envelopes: Vec<Envelope>,
        cfg: &Arc<LiveConfigSnapshot>,
        turn_abort: &CancelToken,
    ) -> Result<(TurnOutcome, u64, usize)> {
        let model_spec = self
            .oracle
            .model(&cfg.default_model)
            .unwrap_or_else(|| ModelSpec::fallback(&cfg.default_model));
        let snapshot = capture_foreground_snapshot(self.events.as_ref(), &self.compactor).await?;
        let trajectory = SpeculativeTrajectory::new(turn_id, snapshot, true, initial_envelopes);

        let surface = TurnSurface::for_foreground(
            &self.capabilities,
            &self.skills,
            self.oracle.as_ref(),
            cfg,
        );
        let active_sources = self.data_plane.active_sources();
        let bots_roster = self.bots.roster_snapshot();
        let media_cache_ttl_ms = i64::try_from(cfg.media_cache_ttl.as_millis()).unwrap_or(i64::MAX);
        let pending_items = trajectory.context_items();

        let (mut ctx, next_media_watermark) = build_foreground_context(ForegroundContextBuild {
            model: &model_spec,
            surface: &surface,
            snapshot: trajectory.snapshot(),
            media_pruned_through_id: self.media_pruned_through_id.load(Ordering::Acquire),
            media_cache_ttl_ms,
            media_keep_recent_turns: cfg.media_keep_recent_turns,
            trigger_parts: trajectory.trigger_parts(),
            pending_items: &pending_items,
            hooks: self.hooks.as_ref(),
            max_dynamic_bytes: cfg.max_dynamic_hook_bytes,
            active_sources: &active_sources,
            bots_roster: &bots_roster,
            now_ms: self.clock.now_ms(),
            cancel: turn_abort,
            events: self.events.as_ref(),
            telemetry: self.telemetry.as_ref(),
            clock: self.clock.as_ref(),
        })
        .await?;
        self.media_pruned_through_id
            .fetch_max(next_media_watermark, Ordering::AcqRel);

        let mut host = ForegroundTurnHost {
            driver: self,
            cfg: Arc::clone(cfg),
            actor_id: "foreground".to_owned(),
            turn_id,
            max_context_tokens: model_spec.max_context_tokens,
            last_used_tokens: 0,
            media_pruned_through_id: next_media_watermark,
            trajectory,
        };

        let deps = TurnDeps {
            model: &cfg.default_model,
            reasoning_effort: cfg.default_reasoning_effort,
            capability_specs: &surface.capabilities,
            bot_policy: None,
            bot_labels: None,
            budget: RunBudget::default(),
            capability_idle_timeout: cfg.capability_idle_timeout,
            stuck_warn_threshold: cfg.stuck_warn_threshold,
            stuck_abort_threshold: cfg.stuck_abort_threshold,
            max_inline_bytes: cfg.max_inline_result_bytes,
            infer: &self.infer,
            registry: &self.capabilities,
            hooks: &self.hooks,
            blobs: &self.blobs,
            telemetry: &self.telemetry,
            clock: &self.clock,
            metrics: &self.metrics,
        };

        let turn_outcome = run_turn(&deps, &mut host, &self.inbox, &mut ctx, turn_abort).await;
        self.finalize_turn_outcome(
            turn_id,
            turn_outcome,
            &mut host,
            cfg,
            model_spec.max_context_tokens,
            turn_abort,
        )
        .await
    }

    async fn finalize_turn_outcome(
        &self,
        turn_id: u64,
        turn_outcome: Result<TurnOutcome>,
        host: &mut ForegroundTurnHost<'_>,
        cfg: &LiveConfigSnapshot,
        max_context_tokens: usize,
        turn_abort: &CancelToken,
    ) -> Result<(TurnOutcome, u64, usize)> {
        match turn_outcome {
            Ok(TurnOutcome::Completed { .. }) => {
                self.flush_staged_actions(host, cfg, turn_abort).await;
                let committed = self.commit_trajectory(turn_id, &host.trajectory).await?;
                Ok((
                    TurnOutcome::Completed {
                        final_event: committed.last().cloned(),
                    },
                    host.last_used_tokens,
                    max_context_tokens,
                ))
            }
            Ok(TurnOutcome::Aborted { .. }) => {
                host.trajectory.discard_staged_actions();
                let committed = self.commit_trajectory(turn_id, &host.trajectory).await?;
                let partial_event = committed
                    .into_iter()
                    .rev()
                    .find(|ev| !matches!(ev.kind, EventKind::User { .. }));
                Ok((
                    TurnOutcome::Aborted { partial_event },
                    host.last_used_tokens,
                    max_context_tokens,
                ))
            }
            Ok(TurnOutcome::NeedsRebase) => Ok((
                TurnOutcome::NeedsRebase,
                host.last_used_tokens,
                max_context_tokens,
            )),
            Err(err) => {
                host.trajectory.discard_staged_actions();
                if !matches!(err, KernelError::Store { .. }) {
                    self.clear_pending_channels(&host.trajectory.channel_event_ids())
                        .await;
                }
                Err(err)
            }
        }
    }

    async fn flush_staged_actions(
        &self,
        host: &mut ForegroundTurnHost<'_>,
        cfg: &LiveConfigSnapshot,
        cancel: &CancelToken,
    ) {
        let actions = host.trajectory.take_staged_actions();
        if actions.is_empty() {
            return;
        }
        let batch_deps = BatchDeps {
            registry: &self.capabilities,
            hooks: &self.hooks,
            blobs: &self.blobs,
            telemetry: &self.telemetry,
            clock: &self.clock,
            metrics: &self.metrics,
            bot_policy: None,
            bot_labels: None,
            idle_timeout: cfg.capability_idle_timeout,
            max_inline_bytes: cfg.max_inline_result_bytes,
        };
        for action in actions {
            let outcome =
                execute_staged_action(batch_deps, &action, &Caller::Foreground, cancel).await;
            host.trajectory.record_access(&outcome.access);
            if let EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } = outcome.result
            {
                host.on_capability_result(&call_id, &action.name, &parts, is_error, false);
                host.trajectory
                    .record_flushed_result(&call_id, parts, is_error);
            }
        }
    }

    async fn commit_trajectory(
        &self,
        turn_id: u64,
        trajectory: &SpeculativeTrajectory,
    ) -> Result<Vec<Event>> {
        let batch = trajectory.normalize_for_commit();
        if batch.events.is_empty() {
            self.clear_pending_channels(&batch.channel_event_ids).await;
            return Ok(Vec::new());
        }
        for ev in &batch.events {
            pin_event_blobs(self.blobs.as_ref(), &ev.kind).await?;
        }
        let expected_version = trajectory.snapshot().version;
        match self
            .events
            .commit_foreground(
                expected_version,
                Some(turn_id),
                batch.events,
                batch.footprint,
            )
            .await?
        {
            ForegroundCommitOutcome::Committed { events, .. } => {
                self.clear_pending_channels(&batch.channel_event_ids).await;
                for ev in &events {
                    self.signals.publish_fact_with(|| Signal::EventAppended {
                        event: ev.clone(),
                        standalone: false,
                    });
                }
                Ok(events)
            }
            ForegroundCommitOutcome::VersionConflict { current_version } => {
                Err(KernelError::store(
                    StoreErrorKind::Conflict,
                    format!(
                        "foreground commit version conflict: expected {expected_version}, current {current_version}"
                    ),
                ))
            }
        }
    }

    async fn clear_pending_channels(&self, channel_event_ids: &[u64]) {
        for &ch_id in channel_event_ids {
            let _ = self.state.delete(&pending_channel_key(ch_id)).await;
        }
    }

    pub(crate) async fn drain_compactor(&self) {
        self.compactor.drain().await;
    }
}

struct ForegroundTurnHost<'a> {
    driver: &'a ForegroundDriver,
    cfg: Arc<LiveConfigSnapshot>,
    actor_id: String,
    turn_id: u64,
    max_context_tokens: usize,
    last_used_tokens: u64,
    media_pruned_through_id: u64,
    trajectory: SpeculativeTrajectory,
}

#[async_trait]
impl TurnHost for ForegroundTurnHost<'_> {
    fn actor_id(&self) -> &str {
        &self.actor_id
    }

    fn caller(&self) -> Caller {
        Caller::Foreground
    }

    fn execution_mode(&self) -> ExecutionMode {
        self.trajectory.execution_mode()
    }

    fn on_delta(&self, delta: InferDelta<'_>) {
        match delta {
            InferDelta::Text(t) if !t.is_empty() => {
                self.driver
                    .data_plane
                    .broadcast_stream(self.turn_id, &StreamFrame::Text { text: t.to_owned() });
            }
            InferDelta::Reasoning(r) if !r.is_empty() => {
                self.driver
                    .data_plane
                    .broadcast_stream(self.turn_id, &StreamFrame::Reasoning { text: r.to_owned() });
            }
            InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
        }
    }

    fn on_capability_calls(&self, calls: &[CapabilityCall]) {
        for call in calls {
            self.driver.data_plane.broadcast_stream(
                self.turn_id,
                &StreamFrame::CapabilityCall {
                    call_id: call.call_id.clone(),
                    name: call.name.clone(),
                    args: call.args.clone(),
                },
            );
        }
    }

    fn on_capability_result(
        &self,
        call_id: &str,
        name: &str,
        parts: &[Part],
        is_error: bool,
        staged: bool,
    ) {
        self.driver.data_plane.broadcast_stream(
            self.turn_id,
            &StreamFrame::CapabilityResult {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                parts: parts.to_vec(),
                is_error,
                staged,
            },
        );
    }

    fn record_call_effect(&mut self, access: &ResourceAccess, staged_action: Option<StagedAction>) {
        if let Some(action) = staged_action {
            self.trajectory.stage_action(action);
        } else {
            self.trajectory.record_access(access);
        }
    }

    async fn on_immediate_barrier(
        &mut self,
        _immediate_names: &[String],
        _cancel: &CancelToken,
    ) -> Result<BarrierDecision> {
        if self.trajectory.is_leased() {
            Ok(BarrierDecision::ExecuteDirect)
        } else {
            Ok(BarrierDecision::Rebase)
        }
    }

    async fn record_step_event(
        &mut self,
        kind: EventKind,
        interrupted: bool,
    ) -> Result<Option<Event>> {
        self.trajectory.record_event(None, kind, interrupted);
        Ok(None)
    }

    async fn record_envelopes(
        &mut self,
        ctx: &mut Context,
        envelopes: Vec<Envelope>,
    ) -> Result<()> {
        let items = self.trajectory.record_envelopes(envelopes);
        ctx.items.extend(items);
        Ok(())
    }

    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()> {
        self.last_used_tokens = usage.total_context_tokens();
        let max_context_u64 = u64::try_from(self.max_context_tokens).unwrap_or(u64::MAX);
        self.driver
            .metrics
            .set_foreground_context(self.last_used_tokens, max_context_u64);
        Ok(())
    }

    async fn emergency_compact(&mut self, ctx: &mut Context, cancel: &CancelToken) -> Result<bool> {
        let head_event_id = self.trajectory.snapshot().head_event_id;
        match self
            .driver
            .compactor
            .compact_now(
                &self.cfg.default_model,
                self.max_context_tokens,
                head_event_id,
                cancel,
            )
            .await
        {
            Ok(Some((compaction, remaining))) => {
                self.trajectory.update_compaction(compaction.clone());
                let active_sources = self.driver.data_plane.active_sources();
                let bots_roster = self.driver.bots.roster_snapshot();
                let pending_items = self.trajectory.context_items();
                ctx.items = project_foreground_items(ForegroundItemsProjection {
                    compaction: Some(&compaction),
                    model_id: &self.cfg.default_model,
                    committed_events: &remaining,
                    trigger_parts: self.trajectory.trigger_parts(),
                    pending_items: &pending_items,
                    media_pruned_through_id: self.media_pruned_through_id,
                    max_dynamic_bytes: self.cfg.max_dynamic_hook_bytes,
                    active_sources: &active_sources,
                    bots_roster: &bots_roster,
                    now_ms: self.driver.clock.now_ms(),
                    cancel,
                    hooks: self.driver.hooks.as_ref(),
                    telemetry: self.driver.telemetry.as_ref(),
                    clock: self.driver.clock.as_ref(),
                })
                .await;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => {
                self.driver.telemetry.record(TelemetryEntry::Trace {
                    kind: "foreground.emergency_compaction_error".to_owned(),
                    payload: json!({
                        "code": err.code(),
                        "message": err.to_string(),
                    }),
                    created_at: self.driver.clock.now_ms(),
                });
                Ok(false)
            }
        }
    }
}
