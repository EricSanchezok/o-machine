// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Singleton Foreground mind driver running on `runtime::PriorityInbox` + `runtime::run_turn`,
//! emitting orthogonal `StreamFrame` live telemetry, and triggering async compaction.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::CapabilityCall;
use proto::event::{Event, EventKind, Part};
use proto::wire::StreamFrame;

use crate::bot::BotPool;
use crate::cancel::CancelToken;
use crate::capability::{Caller, CapabilityRegistry, RunBudget};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::foreground::compactor::ForegroundCompactor;
use crate::foreground::context::{
    ForegroundContextBuild, build_foreground_context, rebuild_foreground_items_after_compaction,
};
use crate::gateway::{Gateway, pending_channel_key};
use crate::oracle::{Context, InferCaller, InferDelta, ModelSpec, Oracle};
use crate::runtime::{
    ContextHook, Envelope, PriorityInbox, StaticSlot, TurnDeps, TurnHost, TurnOutcome, run_turn,
};
use crate::store::{BlobStore, EventStore, NewEvent, StateStore, pin_event_blobs};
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

pub(crate) struct ForegroundDriverInit {
    pub(crate) model: String,
    pub(crate) max_static_bytes: usize,
    pub(crate) max_dynamic_bytes: usize,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_bytes: usize,
    pub(crate) static_slots: Arc<[StaticSlot]>,
    pub(crate) hooks: Arc<[Arc<dyn ContextHook>]>,
    pub(crate) inbox: Arc<PriorityInbox>,
    pub(crate) compactor: Arc<ForegroundCompactor>,
    pub(crate) gateway: Arc<Gateway>,
    pub(crate) bots: Arc<BotPool>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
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
    model: String,
    max_static_bytes: usize,
    max_dynamic_bytes: usize,
    capability_idle_timeout: Duration,
    stuck_warn_threshold: usize,
    stuck_abort_threshold: usize,
    max_inline_bytes: usize,
    static_slots: Arc<[StaticSlot]>,
    hooks: Arc<[Arc<dyn ContextHook>]>,
    inbox: Arc<PriorityInbox>,
    compactor: Arc<ForegroundCompactor>,
    gateway: Arc<Gateway>,
    bots: Arc<BotPool>,
    capabilities: Arc<CapabilityRegistry>,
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
}

impl ForegroundDriver {
    pub(crate) fn new(init: ForegroundDriverInit) -> Self {
        Self {
            model: init.model,
            max_static_bytes: init.max_static_bytes,
            max_dynamic_bytes: init.max_dynamic_bytes,
            capability_idle_timeout: init.capability_idle_timeout,
            stuck_warn_threshold: init.stuck_warn_threshold,
            stuck_abort_threshold: init.stuck_abort_threshold,
            max_inline_bytes: init.max_inline_bytes,
            static_slots: init.static_slots,
            hooks: init.hooks,
            inbox: init.inbox,
            compactor: init.compactor,
            gateway: init.gateway,
            bots: init.bots,
            capabilities: init.capabilities,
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
        }
    }

    /// Awaits the next non-empty batch in `fg_inbox` and executes one complete Foreground turn.
    pub(crate) async fn step(&self) -> Result<Option<Event>> {
        let initial_envelopes = self.inbox.wait_and_drain(&self.shutdown).await?;
        let _busy = ForegroundBusyGuard::acquire(&self.metrics);

        let turn_id = self.turn_seq.fetch_add(1, Ordering::Relaxed);
        let turn_abort = self.shutdown.child();
        let _fg_abort_guard = self.gateway.register_foreground_turn(turn_abort.clone());

        let model_spec = self.oracle.model(&self.model).unwrap_or_else(|| ModelSpec {
            id: self.model.clone(),
            vendor: "unknown".to_owned(),
            supported_mimes: vec!["*/*".to_owned()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
        });
        let context_limit_u64 = u64::try_from(model_spec.max_context_tokens).unwrap_or(u64::MAX);

        let mut host = ForegroundTurnHost {
            driver: self,
            actor_id: "foreground".to_owned(),
            turn_id,
            context_limit: model_spec.max_context_tokens,
            context_limit_u64,
            last_used_tokens: 0,
        };

        let initial_events = host.persist_envelopes(initial_envelopes).await?;
        let turn_start_id = initial_events.first().map_or(u64::MAX, |e| e.id);
        let compaction = self.compactor.load().await?;
        let bot_claims = self.capabilities.bot_group_claims();
        let active_sources = self.gateway.active_sources();
        let bots_roster = self.bots.roster_snapshot();

        let mut ctx = build_foreground_context(ForegroundContextBuild {
            model: &model_spec,
            bot_claims: &bot_claims,
            static_slots: &self.static_slots,
            max_static_bytes: self.max_static_bytes,
            compaction: compaction.as_ref(),
            turn_start_id,
            initial_events: &initial_events,
            hooks: &self.hooks,
            max_dynamic_bytes: self.max_dynamic_bytes,
            active_sources: &active_sources,
            bots_roster: &bots_roster,
            now_ms: self.clock.now_ms(),
            events: self.events.as_ref(),
        })
        .await?;

        let fg_specs = self.capabilities.foreground_capabilities();
        let deps = TurnDeps {
            model: &self.model,
            capability_specs: &fg_specs,
            budget: RunBudget::default(),
            capability_idle_timeout: self.capability_idle_timeout,
            stuck_warn_threshold: self.stuck_warn_threshold,
            stuck_abort_threshold: self.stuck_abort_threshold,
            max_inline_bytes: self.max_inline_bytes,
            infer: &self.infer,
            registry: &self.capabilities,
            blobs: &self.blobs,
            telemetry: &self.telemetry,
            clock: &self.clock,
            metrics: &self.metrics,
        };

        let res = run_turn(&deps, &mut host, &self.inbox, &mut ctx, &turn_abort).await;
        match res {
            Ok(TurnOutcome::Completed { final_event }) => {
                self.gateway.broadcast_stream(
                    turn_id,
                    &StreamFrame::End {
                        event_id: Some(final_event.id),
                    },
                );
                self.compactor
                    .maybe_spawn(host.last_used_tokens, model_spec.max_context_tokens);
                Ok(Some(final_event))
            }
            Ok(TurnOutcome::Aborted { partial_event }) => {
                self.gateway.broadcast_stream(
                    turn_id,
                    &StreamFrame::End {
                        event_id: partial_event.as_ref().map(|e| e.id),
                    },
                );
                Ok(partial_event)
            }
            Err(KernelError::Cancelled) => {
                self.gateway
                    .broadcast_stream(turn_id, &StreamFrame::End { event_id: None });
                Ok(None)
            }
            Err(err) => {
                self.gateway.broadcast_stream(
                    turn_id,
                    &StreamFrame::Error {
                        code: err.code().to_owned(),
                        message: err.to_string(),
                        retryable: err.is_retryable(),
                    },
                );
                self.gateway
                    .broadcast_stream(turn_id, &StreamFrame::End { event_id: None });
                Err(err)
            }
        }
    }

    pub(crate) async fn drain_compactor(&self) {
        self.compactor.drain().await;
    }
}

struct ForegroundTurnHost<'a> {
    driver: &'a ForegroundDriver,
    actor_id: String,
    turn_id: u64,
    context_limit: usize,
    context_limit_u64: u64,
    last_used_tokens: u64,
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
                .append(NewEvent::foreground(env.source, kind, false))
                .await?
                .into_event();
            if let Some(ch_id) = env.channel_event_id {
                let _ = self.driver.state.delete(&pending_channel_key(ch_id)).await;
            }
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
                    .gateway
                    .broadcast_stream(self.turn_id, &StreamFrame::Text { text: t.to_owned() });
            }
            InferDelta::Reasoning(r) if !r.is_empty() => {
                self.driver
                    .gateway
                    .broadcast_stream(self.turn_id, &StreamFrame::Reasoning { text: r.to_owned() });
            }
            InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
        }
    }

    fn on_capability_calls(&self, calls: &[CapabilityCall]) {
        for call in calls {
            self.driver.gateway.broadcast_stream(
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
        self.driver.gateway.broadcast_stream(
            self.turn_id,
            &StreamFrame::CapabilityResult {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                parts: parts.to_vec(),
                is_error,
            },
        );
    }

    async fn commit_step_event(&mut self, kind: EventKind, interrupted: bool) -> Result<Event> {
        pin_event_blobs(self.driver.blobs.as_ref(), &kind).await?;
        Ok(self
            .driver
            .events
            .append(NewEvent::foreground(None, kind, interrupted))
            .await?
            .into_event())
    }

    async fn commit_envelopes(
        &mut self,
        ctx: &mut Context,
        envelopes: Vec<Envelope>,
    ) -> Result<()> {
        let events = self.persist_envelopes(envelopes).await?;
        for ev in events {
            ctx.items.push(ev.kind);
        }
        Ok(())
    }

    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()> {
        self.last_used_tokens = usage.total_context_tokens();
        self.driver
            .metrics
            .set_foreground_context(self.last_used_tokens, self.context_limit_u64);
        Ok(())
    }

    async fn emergency_compact(&mut self, ctx: &mut Context, cancel: &CancelToken) -> Result<bool> {
        match self
            .driver
            .compactor
            .compact_now(self.context_limit, cancel)
            .await
        {
            Ok(Some(compaction)) => {
                rebuild_foreground_items_after_compaction(
                    &mut ctx.items,
                    &compaction,
                    self.driver.events.as_ref(),
                )
                .await?;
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
