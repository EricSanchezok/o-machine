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
use crate::capability::{Caller, CapabilityRegistry, RunBudget};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::compactor::ForegroundCompactor;
use crate::foreground::context::{
    ForegroundContextBuild, ForegroundItemsProjection, build_foreground_context,
    capture_foreground_snapshot, project_foreground_items,
};
use crate::hook::HookRegistry;
use crate::oracle::{Context, InferCaller, InferDelta, ModelSpec, Oracle};
use crate::runtime::{
    Envelope, LiveConfig, LiveConfigSnapshot, PriorityInbox, TurnDeps, TurnHost, TurnOutcome,
    TurnSurface, run_turn,
};
use crate::signal::SignalBus;
use crate::skill::SkillRegistry;
use crate::store::{
    BlobStore, EventStore, NewEvent, StateStore, channel_input_idempotency_key,
    pending_channel_key, pin_event_blobs,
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
                self.data_plane.broadcast_stream(
                    turn_id,
                    &StreamFrame::End {
                        event_id: Some(final_event.id),
                    },
                );
                self.signals.publish(Signal::TurnFinished {
                    actor: Actor::Foreground,
                    turn_id,
                    aborted: false,
                    final_event_id: Some(final_event.id),
                });
                self.compactor
                    .maybe_spawn(last_used_tokens, max_context_tokens);
                Ok(Some(final_event))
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
            Err(KernelError::Cancelled) => {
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

        let mut host = ForegroundTurnHost {
            driver: self,
            cfg: Arc::clone(cfg),
            actor_id: "foreground".to_owned(),
            turn_id,
            max_context_tokens: model_spec.max_context_tokens,
            last_used_tokens: 0,
            media_pruned_through_id: 0,
            turn_start_id: u64::MAX,
            turn_user_events: Vec::new(),
        };

        let initial_events = host.persist_envelopes(initial_envelopes).await?;
        host.turn_start_id = initial_events.first().map_or(u64::MAX, |e| e.id);
        host.turn_user_events = initial_events;
        let snapshot = capture_foreground_snapshot(self.events.as_ref(), &self.compactor).await?;
        let surface = TurnSurface::for_foreground(
            &self.capabilities,
            &self.skills,
            self.oracle.as_ref(),
            cfg,
        );
        let active_sources = self.data_plane.active_sources();
        let bots_roster = self.bots.roster_snapshot();
        let media_cache_ttl_ms = i64::try_from(cfg.media_cache_ttl.as_millis()).unwrap_or(i64::MAX);

        let (mut ctx, next_media_watermark) = build_foreground_context(ForegroundContextBuild {
            model: &model_spec,
            surface: &surface,
            snapshot: &snapshot,
            media_pruned_through_id: self.media_pruned_through_id.load(Ordering::Acquire),
            media_cache_ttl_ms,
            media_keep_recent_turns: cfg.media_keep_recent_turns,
            turn_start_id: host.turn_start_id,
            initial_events: &host.turn_user_events,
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
        host.media_pruned_through_id = next_media_watermark;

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

        let outcome = run_turn(&deps, &mut host, &self.inbox, &mut ctx, turn_abort).await?;
        Ok((
            outcome,
            host.last_used_tokens,
            model_spec.max_context_tokens,
        ))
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
    turn_start_id: u64,
    turn_user_events: Vec<Event>,
}

impl ForegroundTurnHost<'_> {
    async fn persist_envelopes(&self, envelopes: Vec<Envelope>) -> Result<Vec<Event>> {
        let mut committed = Vec::with_capacity(envelopes.len());
        for env in envelopes {
            let kind = EventKind::User { parts: env.parts };
            pin_event_blobs(self.driver.blobs.as_ref(), &kind).await?;
            let ev = self
                .driver
                .events
                .append(
                    NewEvent::foreground(env.source, kind, false).with_idempotency_key(
                        env.channel_event_id.map(channel_input_idempotency_key),
                    ),
                )
                .await?
                .into_event();
            if let Some(ch_id) = env.channel_event_id {
                let _ = self.driver.state.delete(&pending_channel_key(ch_id)).await;
            }
            self.driver
                .signals
                .publish_fact_with(|| Signal::EventAppended {
                    event: ev.clone(),
                    standalone: false,
                });
            committed.push(ev);
        }
        Ok(committed)
    }
}

#[async_trait]
impl TurnHost for ForegroundTurnHost<'_> {
    fn actor_id(&self) -> &str {
        &self.actor_id
    }

    fn caller(&self) -> Caller {
        Caller::Foreground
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

    fn on_capability_result(&self, call_id: &str, name: &str, parts: &[Part], is_error: bool) {
        self.driver.data_plane.broadcast_stream(
            self.turn_id,
            &StreamFrame::CapabilityResult {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                parts: parts.to_vec(),
                is_error,
                staged: false,
            },
        );
    }

    async fn commit_step_event(&mut self, kind: EventKind, interrupted: bool) -> Result<Event> {
        pin_event_blobs(self.driver.blobs.as_ref(), &kind).await?;
        let ev = self
            .driver
            .events
            .append(NewEvent::foreground(None, kind, interrupted))
            .await?
            .into_event();
        self.driver
            .signals
            .publish_fact_with(|| Signal::EventAppended {
                event: ev.clone(),
                standalone: false,
            });
        Ok(ev)
    }

    async fn commit_envelopes(
        &mut self,
        ctx: &mut Context,
        envelopes: Vec<Envelope>,
    ) -> Result<()> {
        let events = self.persist_envelopes(envelopes).await?;
        for ev in events {
            ctx.items.push(ev.kind.clone());
            self.turn_user_events.push(ev);
        }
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
        match self
            .driver
            .compactor
            .compact_now(&self.cfg.default_model, self.max_context_tokens, cancel)
            .await
        {
            Ok(Some((compaction, remaining))) => {
                let active_sources = self.driver.data_plane.active_sources();
                let bots_roster = self.driver.bots.roster_snapshot();
                ctx.items = project_foreground_items(ForegroundItemsProjection {
                    compaction: Some(&compaction),
                    model_id: &self.cfg.default_model,
                    turn_start_id: self.turn_start_id,
                    trigger_events: &self.turn_user_events,
                    uncompacted_events: &remaining,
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
