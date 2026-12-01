// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground `Engine`, `ContextHook` pipeline, `Gateway`, and top-level `Kernel` runtime.

pub mod builtins;
pub mod gateway;
pub mod queue;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{Event, EventKind, Part, Source};
use proto::wire::StreamFrame;
use serde_json::json;

pub use builtins::{CancelCapability, DispatchCapability, SendCapability, SteerCapability};
pub use gateway::{DataSession, Gateway, GatewayDeps, TokenPolicy};
pub use queue::{ActiveTurnGuard, Interrupt, InterruptKind, InterruptQueue, Priority};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, InferDelta, ModelSpec, Oracle};
use crate::store::{BlobStore, EventStore, StateStore, Timeline};
use crate::telemetry::Telemetry;
use crate::worker::{
    Capability, CapabilityRegistry, Job, JobFinishCallback, JobOutcome, ReadBlobCapability,
    TurnLoopParams, TurnOutcome, WorkerConfig, WorkerPool, WorkerPoolDeps, run_turn_loop,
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
        events: &dyn EventStore,
        state: &dyn StateStore,
        view: &RuntimeView,
        ctx: &mut Context,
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
        events: &dyn EventStore,
        _state: &dyn StateStore,
        view: &RuntimeView,
        ctx: &mut Context,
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
            worker: WorkerConfig::default(),
        }
    }
}

/// Dependency bundle passed to [`Kernel::new`].
pub struct KernelDeps {
    pub config: KernelConfig,
    pub events: Arc<dyn EventStore>,
    pub state: Arc<dyn StateStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub oracle: Arc<dyn Oracle>,
    pub telemetry: Arc<dyn Telemetry>,
    /// Ordered `ContextHook` pipeline (defaults to [`DefaultContextHook`] when empty).
    pub hooks: Vec<Arc<dyn ContextHook>>,
}

/// Complete cloud-authoritative microkernel assembling `Gateway`, `InterruptQueue`, `WorkerPool`,
/// `CapabilityRegistry`, and the full-duplex Foreground turn loop.
pub struct Kernel {
    config: KernelConfig,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    telemetry: Arc<dyn Telemetry>,
    hooks: Vec<Arc<dyn ContextHook>>,
    capabilities: Arc<CapabilityRegistry>,
    workers: Arc<WorkerPool>,
    gateway: Arc<Gateway>,
    inbox: InterruptQueue,
    foreground_builtins: Vec<Arc<dyn Capability>>,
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
    /// Wires and initializes a new [`Kernel`] instance.
    pub fn new(deps: KernelDeps) -> Self {
        let shutdown = CancelToken::new();
        let inbox = InterruptQueue::new();
        let capabilities = Arc::new(CapabilityRegistry::new());

        let inbox_for_workers = inbox.clone();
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

        let workers = Arc::new(WorkerPool::new(WorkerPoolDeps {
            config: deps.config.worker.clone(),
            events: Arc::clone(&deps.events),
            state: Arc::clone(&deps.state),
            blobs: Arc::clone(&deps.blobs),
            oracle: Arc::clone(&deps.oracle),
            telemetry: Arc::clone(&deps.telemetry),
            registry: Arc::clone(&capabilities),
            on_finish,
            root_cancel: shutdown.clone(),
        }));

        let gateway = Arc::new(Gateway::new(GatewayDeps {
            events: Arc::clone(&deps.events),
            state: Arc::clone(&deps.state),
            blobs: Arc::clone(&deps.blobs),
            oracle: Arc::clone(&deps.oracle),
            capabilities: Arc::clone(&capabilities),
            workers: Arc::clone(&workers),
            inbox: inbox.clone(),
            session_buffer_capacity: deps.config.session_buffer_capacity,
            max_sync_batch: deps.config.max_sync_batch,
        }));

        let foreground_builtins: Vec<Arc<dyn Capability>> = vec![
            Arc::new(DispatchCapability::new(
                Arc::clone(&workers),
                deps.config.inline_dispatch_wait,
            )),
            Arc::new(SteerCapability::new(Arc::clone(&workers))),
            Arc::new(CancelCapability::new(Arc::clone(&workers))),
            Arc::new(SendCapability::new(
                Arc::clone(&deps.events),
                Arc::clone(&gateway),
            )),
            Arc::new(ReadBlobCapability::new(
                deps.config.worker.max_inline_result_bytes,
            )),
        ];
        let foreground_specs = foreground_builtins
            .iter()
            .map(|cap| cap.spec().clone())
            .collect();

        let hooks: Vec<Arc<dyn ContextHook>> = if deps.hooks.is_empty() {
            vec![Arc::new(DefaultContextHook::default())]
        } else {
            deps.hooks
        };

        Self {
            config: deps.config,
            events: deps.events,
            state: deps.state,
            blobs: deps.blobs,
            oracle: deps.oracle,
            telemetry: deps.telemetry,
            hooks,
            capabilities,
            workers,
            gateway,
            inbox,
            foreground_builtins,
            foreground_specs,
            shutdown,
            turn_seq: AtomicU64::new(1),
        }
    }

    /// Accesses the shared [`Gateway`].
    #[inline]
    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.gateway
    }

    /// Accesses the shared [`CapabilityRegistry`].
    #[inline]
    pub fn capabilities(&self) -> &Arc<CapabilityRegistry> {
        &self.capabilities
    }

    /// Accesses the shared [`WorkerPool`].
    #[inline]
    pub fn workers(&self) -> &Arc<WorkerPool> {
        &self.workers
    }

    /// Accesses the Foreground [`InterruptQueue`].
    #[inline]
    pub fn inbox(&self) -> &InterruptQueue {
        &self.inbox
    }

    /// Initiates cooperative shutdown of both the Foreground loop and all active jobs.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Scans `StateStore` for stale in-flight job markers left behind by a previous process crash
    /// and enqueues recovery `JobFinished` notifications into `inbox`.
    pub async fn recover(&self) -> Result<Vec<Job>> {
        self.workers.recover_interrupted_jobs().await
    }

    async fn build_turn_context(&self, triggers: Vec<Interrupt>) -> Result<Context> {
        let model_spec = self
            .oracle
            .model(&self.config.foreground_model)
            .ok_or_else(|| KernelError::ModelNotFound(self.config.foreground_model.clone()))?;

        let view = RuntimeView {
            triggers,
            model: model_spec,
            active_jobs: self.workers.active_jobs(),
            capabilities: self.capabilities.snapshot(),
            active_sources: self.gateway.active_sources(),
            now: current_unix_millis(),
        };

        let mut ctx = Context::default();
        for hook in &self.hooks {
            hook.build(self.events.as_ref(), self.state.as_ref(), &view, &mut ctx)
                .await?;
        }
        Ok(ctx)
    }

    /// Dequeues and executes a single Foreground turn batch from `inbox`.
    pub async fn step(&self) -> Result<TurnOutcome> {
        let (triggers, turn_cancel, _active_guard) = self.inbox.begin_turn(&self.shutdown).await?;

        let target_source = select_reply_source(&triggers);
        let target_source_id = target_source.as_ref().map(|s| s.id.clone());
        let turn_id = self.turn_seq.fetch_add(1, Ordering::Relaxed);
        let mut ctx = self.build_turn_context(triggers).await?;

        let builtins = &self.foreground_builtins;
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
            if let Some(dst) = stream_target {
                match delta {
                    InferDelta::Text(t) if !t.is_empty() => {
                        gateway.push_stream(
                            dst,
                            turn_id,
                            &StreamFrame::Text { text: t.to_owned() },
                        );
                    }
                    InferDelta::Reasoning(r) if !r.is_empty() => {
                        gateway.push_stream(
                            dst,
                            turn_id,
                            &StreamFrame::Reasoning { text: r.to_owned() },
                        );
                    }
                    InferDelta::Text(_) | InferDelta::Reasoning(_) => {}
                }
            }
        };
        let on_event = |ev: &Event| {
            gateway.push_event(ev);
        };

        let loop_res = run_turn_loop(
            TurnLoopParams {
                caller: "foreground",
                model: &self.config.foreground_model,
                job_id: None,
                source: target_source,
                affinity_target: target_source_id.clone(),
                max_steps: self.config.foreground_max_steps.max(1),
                max_inline_bytes: self.config.worker.max_inline_result_bytes,
                capability_specs: &self.foreground_specs,
                resolve_capability: &resolve_builtin,
                registry: &self.capabilities,
                events: self.events.as_ref(),
                blobs: &self.blobs,
                telemetry: self.telemetry.as_ref(),
                oracle: self.oracle.as_ref(),
                on_delta: &on_delta,
                on_event: &on_event,
            },
            &mut ctx,
            None,
            &turn_cancel,
        )
        .await;

        if let Some(dst) = target_source_id.as_ref() {
            let end_event_id = match &loop_res {
                Ok(TurnOutcome::Completed { final_event }) => Some(final_event.id),
                Ok(TurnOutcome::Interrupted { partial_event }) => {
                    partial_event.as_ref().map(|ev| ev.id)
                }
                Err(_) => None,
            };
            self.gateway.push_stream(
                dst,
                turn_id,
                &StreamFrame::End {
                    event_id: end_event_id,
                },
            );
        }

        loop_res
    }

    /// Runs the Foreground turn loop continuously until [`Kernel::shutdown`] is triggered.
    pub async fn run(&self) -> Result<()> {
        loop {
            match self.step().await {
                Ok(_) => {}
                Err(KernelError::ShuttingDown) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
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

fn current_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
