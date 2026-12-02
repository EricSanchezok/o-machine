// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground `Engine`, `ContextHook` pipeline, `Gateway`, and top-level `Kernel` runtime.

mod builtins;
mod gateway;
mod queue;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use proto::SourceId;
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{Event, EventKind, Part, Source};
use proto::wire::StreamFrame;
use serde_json::json;

pub use gateway::{DataSession, Gateway, TokenPolicy};
pub use queue::{Interrupt, InterruptKind, InterruptQueue, Priority};

use builtins::{CancelCapability, DispatchCapability, SendCapability, SteerCapability};
use gateway::GatewayInit;

use crate::cancel::CancelToken;
use crate::clock::{Clock, SystemClock};
use crate::error::{KernelError, Result};
use crate::oracle::{
    Context, GenerateRequest, InferCaller, InferDelta, InferOutcome, ModelSpec, Oracle,
};
use crate::store::{BlobStore, EventStore, StateStore, Timeline};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};
use crate::worker::offload::ReadBlobCapability;
use crate::worker::pool::{JobFinishCallback, WorkerPoolInit};
use crate::worker::turn::{TurnOutcome, TurnParams, execute_turn};
use crate::worker::{
    Capability, CapabilityRegistry, Job, JobBudget, JobOutcome, WorkerConfig, WorkerPool,
};

/// Read-only runtime situational snapshot passed to every [`ContextHook`] at turn start.
#[derive(Debug, Clone)]
pub struct RuntimeView {
    /// Coalesced interrupt batch triggering this Foreground turn.
    pub triggers: Vec<Interrupt>,
    /// Capabilities and context budget of the primary Foreground model.
    pub model: ModelSpec,
    /// `O(1)` snapshot of currently running background jobs.
    pub active_jobs: Arc<[Job]>,
    /// `O(1)` snapshot of currently online external capabilities.
    pub capabilities: Arc<[CapabilitySpec]>,
    /// `O(1)` snapshot of currently connected Data Plane client sources.
    pub active_sources: Arc<[Source]>,
    /// Turn start timestamp in Unix epoch milliseconds.
    pub now: i64,
}

/// Pluggable projection hook assembling `Context` prior to Foreground inference.
#[async_trait]
pub trait ContextHook: Send + Sync {
    /// Populates or enriches `ctx` from authoritative `events`, `state`, and live `view`.
    async fn build(
        &self,
        ctx: &mut Context,
        events: &dyn EventStore,
        state: &dyn StateStore,
        view: &RuntimeView,
    ) -> Result<()>;
}

/// Built-in baseline [`ContextHook`] projecting recent main-timeline history, live capability
/// directory awareness, and synthetic `JobFinished` notifications when no custom hook overrides it.
#[derive(Debug, Clone)]
pub struct DefaultContextHook {
    /// Optional base persona/system instructions.
    pub system_prompt: Option<String>,
    /// Maximum number of recent `Timeline::Main` events loaded into the sliding window.
    pub history_limit: usize,
}

impl Default for DefaultContextHook {
    fn default() -> Self {
        Self {
            system_prompt: None,
            history_limit: 64,
        }
    }
}

#[async_trait]
impl ContextHook for DefaultContextHook {
    async fn build(
        &self,
        ctx: &mut Context,
        events: &dyn EventStore,
        _state: &dyn StateStore,
        view: &RuntimeView,
    ) -> Result<()> {
        if let Some(prompt) = &self.system_prompt {
            ctx.system.push(Part::text(prompt.clone()));
        }

        if !view.capabilities.is_empty() || !view.active_jobs.is_empty() {
            ctx.system.push(Part::text(
                json!({
                    "online_capabilities": view.capabilities.as_ref(),
                    "active_jobs": view.active_jobs.as_ref(),
                    "active_sources": view.active_sources.as_ref(),
                    "now": view.now,
                })
                .to_string(),
            ));
        }

        let recent = events
            .tail(
                Timeline::Main { source_id: None },
                self.history_limit.max(1),
            )
            .await?;
        let last_tail_id = recent.last().map_or(0, |ev| ev.id);
        for ev in recent {
            ctx.items.push(ev.kind);
        }

        for trigger in &view.triggers {
            match &trigger.kind {
                InterruptKind::Input(ev) if ev.id > last_tail_id => {
                    ctx.items.push(ev.kind.clone());
                }
                InterruptKind::JobFinished { job, outcome } => {
                    ctx.items.push(EventKind::User {
                        parts: vec![Part::text(
                            json!({
                                "background_job_finished": {
                                    "job": job,
                                    "outcome": outcome,
                                }
                            })
                            .to_string(),
                        )],
                    });
                }
                InterruptKind::Input(_) | InterruptKind::Cancel { .. } => {}
            }
        }
        Ok(())
    }
}

/// Top-level runtime configuration and operational guardrails for [`Kernel`].
#[derive(Debug, Clone)]
pub struct KernelConfig {
    /// Logical route alias or explicit model ID for the Foreground loop.
    pub foreground_model: String,
    /// Maximum tool-call steps permitted in a single Foreground turn.
    pub foreground_max_steps: usize,
    /// Maximum duration `dispatch` waits inline before detaching a job to background execution.
    pub inline_dispatch_wait: Duration,
    /// Bounded per-session `ServerFrame` / `CapabilityInbound` channel capacity in `Gateway`.
    pub session_buffer_capacity: usize,
    /// Maximum events returned per `ClientFrame::Sync` page.
    pub max_sync_batch: usize,
    /// Interval between automatic `TelemetryEntry::Metrics` time-series samples in [`Kernel::run`]
    /// (`Duration::from_secs(30)` default; `Duration::ZERO` disables automatic background sampling).
    pub metrics_sample_interval: Duration,
    /// Retention horizon for unpinned ephemeral blobs (`72 hours` default) before [`Kernel::sweep_expired_blobs`].
    pub ephemeral_blob_ttl: Duration,
    /// Background `WorkerPool` configuration and guardrails.
    pub worker: WorkerConfig,
}

impl Default for KernelConfig {
    fn default() -> Self {
        Self {
            foreground_model: "foreground".to_owned(),
            foreground_max_steps: 16,
            inline_dispatch_wait: Duration::from_millis(250),
            session_buffer_capacity: 128,
            max_sync_batch: 256,
            metrics_sample_interval: Duration::from_secs(30),
            ephemeral_blob_ttl: Duration::from_hours(72),
            worker: WorkerConfig::default(),
        }
    }
}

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

/// Complete cloud-authoritative microkernel assembling `Gateway`, `InterruptQueue`, `WorkerPool`,
/// `CapabilityRegistry`, `RuntimeMetrics`, and the full-duplex Foreground turn engine.
pub struct Kernel {
    /// Monotonic non-decreasing wall-clock source (`SystemClock` by default).
    pub clock: Arc<dyn Clock>,
    /// Authoritative append-only event tape.
    pub events: Arc<dyn EventStore>,
    /// Derived key-value state and hot-reloadable configuration store.
    pub state: Arc<dyn StateStore>,
    /// Content-addressed multimodal asset and offloaded output store.
    pub blobs: Arc<dyn BlobStore>,
    /// Unified multi-model streaming router.
    pub oracle: Arc<dyn Oracle>,
    /// Non-blocking usage, time-series, and diagnostic telemetry sink.
    pub telemetry: Arc<dyn Telemetry>,
    /// Lock-free live in-memory atomic registers for instantaneous system monitoring.
    pub metrics: Arc<RuntimeMetrics>,
    /// Ordered `ContextHook` pipeline projecting `Context` before each Foreground turn.
    pub hooks: Vec<Arc<dyn ContextHook>>,
    /// Online external capability directory and ordered `Resource` lease coordinator.
    pub capabilities: Arc<CapabilityRegistry>,
    /// Concurrent background execution pool.
    pub workers: Arc<WorkerPool>,
    /// Three-plane authentication and session gateway.
    pub gateway: Arc<Gateway>,
    /// Four-level priority interrupt queue driving Foreground wakeups.
    pub inbox: Arc<InterruptQueue>,

    config: KernelConfig,
    infer: InferCaller,
    foreground_capabilities: Vec<Arc<dyn Capability>>,
    foreground_specs: Vec<CapabilitySpec>,
    shutdown: CancelToken,
    turn_seq: AtomicU64,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("config", &self.config)
            .field("queued_interrupts", &self.inbox.len())
            .field("active_jobs", &self.workers.active_jobs().len())
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Wires and initializes a new [`Kernel`] instance backed by [`SystemClock`]
    /// (`hooks` defaults to [`DefaultContextHook`] when empty).
    pub fn new(
        config: KernelConfig,
        events: Arc<dyn EventStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        oracle: Arc<dyn Oracle>,
        telemetry: Arc<dyn Telemetry>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> Self {
        Self::with_clock(
            config,
            SystemClock::shared(),
            events,
            state,
            blobs,
            oracle,
            telemetry,
            hooks,
        )
    }

    /// Wires and initializes a new [`Kernel`] instance with an explicit [`Clock`] implementation
    /// (for deterministic virtual-time testing or replay).
    #[allow(clippy::too_many_arguments)]
    pub fn with_clock(
        config: KernelConfig,
        clock: Arc<dyn Clock>,
        events: Arc<dyn EventStore>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        oracle: Arc<dyn Oracle>,
        telemetry: Arc<dyn Telemetry>,
        hooks: Vec<Arc<dyn ContextHook>>,
    ) -> Self {
        let shutdown = CancelToken::new();
        let metrics = Arc::new(RuntimeMetrics::new());
        let inbox = Arc::new(InterruptQueue::with_metrics(Arc::clone(&metrics)));
        let capabilities = Arc::new(CapabilityRegistry::with_metrics(Arc::clone(&metrics)));
        let infer = InferCaller::new(
            Arc::clone(&clock),
            Arc::clone(&oracle),
            Arc::clone(&blobs),
            Arc::clone(&telemetry),
            Arc::clone(&metrics),
        );

        let inbox_for_workers = Arc::clone(&inbox);
        let on_finish: JobFinishCallback = Arc::new(move |job, outcome| {
            let priority = match &outcome {
                JobOutcome::Failed { .. } => Priority::High,
                JobOutcome::Completed { .. } | JobOutcome::Cancelled => Priority::Normal,
            };
            inbox_for_workers.push(Interrupt {
                priority,
                kind: InterruptKind::JobFinished { job, outcome },
            });
        });

        let workers = Arc::new(WorkerPool::new(WorkerPoolInit {
            config: config.worker.clone(),
            clock: Arc::clone(&clock),
            events: Arc::clone(&events),
            state: Arc::clone(&state),
            blobs: Arc::clone(&blobs),
            infer: infer.clone(),
            telemetry: Arc::clone(&telemetry),
            metrics: Arc::clone(&metrics),
            registry: Arc::clone(&capabilities),
            on_finish,
            root_cancel: shutdown.clone(),
        }));

        let gateway = Arc::new(Gateway::new(GatewayInit {
            events: Arc::clone(&events),
            state: Arc::clone(&state),
            blobs: Arc::clone(&blobs),
            oracle: Arc::clone(&oracle),
            telemetry: Arc::clone(&telemetry),
            metrics: Arc::clone(&metrics),
            capabilities: Arc::clone(&capabilities),
            workers: Arc::clone(&workers),
            inbox: Arc::clone(&inbox),
            session_buffer_capacity: config.session_buffer_capacity,
            max_sync_batch: config.max_sync_batch,
        }));

        let foreground_capabilities: Vec<Arc<dyn Capability>> = vec![
            Arc::new(DispatchCapability::new(
                Arc::clone(&workers),
                config.inline_dispatch_wait,
            )),
            Arc::new(SteerCapability::new(Arc::clone(&workers))),
            Arc::new(CancelCapability::new(Arc::clone(&workers))),
            Arc::new(SendCapability::new(
                Arc::clone(&events),
                Arc::clone(&gateway),
            )),
            Arc::new(ReadBlobCapability::new(
                config.worker.max_inline_result_bytes,
            )),
        ];
        let foreground_specs = foreground_capabilities
            .iter()
            .map(|cap| cap.spec().clone())
            .collect();

        let hooks: Vec<Arc<dyn ContextHook>> = if hooks.is_empty() {
            vec![Arc::new(DefaultContextHook::default())]
        } else {
            hooks
        };

        Self {
            clock,
            events,
            state,
            blobs,
            oracle,
            telemetry,
            metrics,
            hooks,
            capabilities,
            workers,
            gateway,
            inbox,
            config,
            infer,
            foreground_capabilities,
            foreground_specs,
            shutdown,
            turn_seq: AtomicU64::new(1),
        }
    }

    /// Executes a metered single-shot non-tool LLM generation request.
    pub async fn generate(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<InferOutcome> {
        self.infer.generate(req, cancel).await
    }

    /// Executes [`Kernel::generate`] and returns concatenated UTF-8 text (`Err(Cancelled)` if interrupted).
    pub async fn generate_text(
        &self,
        req: GenerateRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<String> {
        self.infer.generate_text(req, cancel).await
    }

    /// Captures an immediate [`RuntimeMetrics`] snapshot and appends it to [`Telemetry`] for curve plotting.
    pub fn sample_metrics(&self) {
        self.telemetry.record(TelemetryEntry::Metrics {
            snapshot: self.metrics.snapshot(),
            created_at: self.clock.now_ms(),
        });
    }

    /// Garbage-collects unpinned ephemeral blobs older than `config.ephemeral_blob_ttl`
    /// relative to `self.clock.now_ms()`, returning the count of removed blobs.
    pub async fn sweep_expired_blobs(&self) -> Result<u64> {
        let ttl_ms = i64::try_from(self.config.ephemeral_blob_ttl.as_millis()).unwrap_or(i64::MAX);
        let cutoff_ms = self.clock.now_ms().saturating_sub(ttl_ms);
        self.blobs.sweep_expired(cutoff_ms).await
    }

    /// Initiates cooperative shutdown of the Foreground loop, background sampler, and all active jobs.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Scans `StateStore` for stale in-flight job markers left behind by a previous process crash
    /// and enqueues recovery `JobFinished` notifications into `inbox`.
    pub async fn recover(&self) -> Result<Vec<Job>> {
        self.workers.recover_interrupted_jobs().await
    }

    async fn build_turn_context(&self, triggers: Vec<Interrupt>) -> Result<(Context, u64)> {
        let model_spec = self
            .oracle
            .model(&self.config.foreground_model)
            .ok_or_else(|| KernelError::ModelNotFound(self.config.foreground_model.clone()))?;
        let context_limit = u64::try_from(model_spec.max_context_tokens).unwrap_or(u64::MAX);

        let view = RuntimeView {
            triggers,
            model: model_spec,
            active_jobs: self.workers.active_jobs(),
            capabilities: self.capabilities.snapshot(),
            active_sources: self.gateway.active_sources(),
            now: self.clock.now_ms(),
        };

        let mut ctx = Context::default();
        for hook in &self.hooks {
            hook.build(&mut ctx, self.events.as_ref(), self.state.as_ref(), &view)
                .await?;
        }
        Ok((ctx, context_limit))
    }

    /// Dequeues and executes a single Foreground turn batch from `inbox`, returning the terminal
    /// or partial interrupted [`Event`] committed to `Timeline::Main` (`None` if cancelled before output).
    pub async fn step(&self) -> Result<Option<Event>> {
        let (triggers, turn_cancel, _active_guard) = self.inbox.begin_turn(&self.shutdown).await?;
        let _turn_cancel_guard = turn_cancel.drop_guard();
        let _busy_guard = ForegroundBusyGuard::acquire(&self.metrics);

        let target_source = select_reply_source(&triggers);
        let target_source_id = target_source.as_ref().map(|s| s.id.clone());
        let turn_id = self.turn_seq.fetch_add(1, Ordering::Relaxed);
        let (mut ctx, context_limit) = self.build_turn_context(triggers).await?;

        let builtins = &self.foreground_capabilities;
        let resolve_builtin = |call: &CapabilityCall| -> Result<Arc<dyn Capability>> {
            builtins
                .iter()
                .find(|cap| cap.spec().name == call.name)
                .cloned()
                .ok_or_else(|| KernelError::CapabilityNotFound {
                    name: call.name.clone(),
                    target: call.target.clone(),
                })
        };

        let gateway = &self.gateway;
        let stream_target = target_source_id.as_ref();
        let on_delta = |delta: InferDelta<'_>| {
            push_turn_delta(gateway, stream_target, turn_id, delta);
        };
        let on_event = |ev: &Event| {
            gateway.push_event(ev);
        };
        let metrics = &self.metrics;
        let on_usage = |usage: &Usage| {
            metrics.set_foreground_context(usage.total_context_tokens(), context_limit);
        };

        let foreground_budget = JobBudget {
            max_steps: Some(self.config.foreground_max_steps.max(1)),
            ..JobBudget::default()
        };
        let loop_res = execute_turn(
            TurnParams {
                caller: "foreground",
                model: &self.config.foreground_model,
                job_id: None,
                source: target_source,
                budget: foreground_budget,
                capability_idle_timeout: self.config.worker.capability_idle_timeout,
                stuck_warn_threshold: self.config.worker.stuck_warn_threshold,
                stuck_abort_threshold: self.config.worker.stuck_abort_threshold,
                max_inline_bytes: self.config.worker.max_inline_result_bytes,
                capability_specs: &self.foreground_specs,
                resolve_capability: &resolve_builtin,
                infer: &self.infer,
                registry: &self.capabilities,
                events: self.events.as_ref(),
                blobs: &self.blobs,
                telemetry: &self.telemetry,
                clock: &self.clock,
                metrics: &self.metrics,
                on_delta: &on_delta,
                on_event: &on_event,
                on_usage: &on_usage,
            },
            &mut ctx,
            None,
            &turn_cancel,
        )
        .await;

        let committed_event = match loop_res {
            Ok(TurnOutcome::Completed { final_event }) => Some(final_event),
            Ok(TurnOutcome::Interrupted { partial_event }) => partial_event,
            Err(err) => {
                if let Some(dst) = target_source_id.as_ref() {
                    self.gateway
                        .push_stream(dst, turn_id, &StreamFrame::End { event_id: None });
                }
                return Err(err);
            }
        };

        if let Some(dst) = target_source_id.as_ref() {
            self.gateway.push_stream(
                dst,
                turn_id,
                &StreamFrame::End {
                    event_id: committed_event.as_ref().map(|ev| ev.id),
                },
            );
        }

        Ok(committed_event)
    }

    async fn run_metrics_sampler(&self) {
        let interval = self.config.metrics_sample_interval;
        if interval.is_zero() {
            self.shutdown.cancelled().await;
            return;
        }

        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while self
            .shutdown
            .run_until_cancelled(ticker.tick())
            .await
            .is_some()
        {
            self.sample_metrics();
        }
    }

    /// Runs the Foreground turn loop and periodic [`RuntimeMetrics`] sampler until [`Kernel::shutdown`] is triggered.
    pub async fn run(&self) -> Result<()> {
        let _shutdown_guard = self.shutdown.drop_guard();
        let foreground_loop = async {
            loop {
                match self.step().await {
                    Ok(_) => {}
                    Err(KernelError::ShuttingDown) => return Ok(()),
                    Err(err) => {
                        self.shutdown.cancel();
                        return Err(err);
                    }
                }
            }
        };

        let (res, ()) = tokio::join!(foreground_loop, self.run_metrics_sampler());
        self.shutdown.cancel();
        self.workers.drain().await;
        let flush_res = self.telemetry.flush().await;
        res.and(flush_res)
    }
}

fn push_turn_delta(
    gateway: &Gateway,
    stream_target: Option<&SourceId>,
    turn_id: u64,
    delta: InferDelta<'_>,
) {
    let Some(dst) = stream_target else {
        return;
    };
    match delta {
        InferDelta::Text(t) if !t.is_empty() => {
            gateway.push_stream(dst, turn_id, &StreamFrame::Text { text: t.to_owned() });
        }
        InferDelta::Reasoning(r) if !r.is_empty() => {
            gateway.push_stream(dst, turn_id, &StreamFrame::Reasoning { text: r.to_owned() });
        }
        InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
    }
}

fn select_reply_source(triggers: &[Interrupt]) -> Option<Source> {
    triggers
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            InterruptKind::Input(ev) => ev.source.clone(),
            InterruptKind::JobFinished { .. } | InterruptKind::Cancel { .. } => None,
        })
        .or_else(|| {
            triggers.iter().rev().find_map(|item| match &item.kind {
                InterruptKind::JobFinished { job, .. } => job.source.clone(),
                InterruptKind::Input(_) | InterruptKind::Cancel { .. } => None,
            })
        })
}
