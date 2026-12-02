// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Isolated concurrent `WorkerPool` executing direct `Capability` jobs and flat `SubTask` loops
//! with panic-supervised tasks, adaptive inline handoff, and graceful shutdown draining.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::{JobId, SourceId, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, InferCaller, InferDelta};
use crate::store::{BlobStore, EventStore, NewEvent, StateStore};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};
use crate::worker::guard::JobBudget;
use crate::worker::offload::ReadBlobCapability;
use crate::worker::registry::{Capability, CapabilityRegistry, InvokeContext};
use crate::worker::turn::{
    ExecuteCapabilityParams, TurnOutcome, TurnParams, execute_capability, execute_turn,
};

/// Execution shape of a background unit in [`WorkerPool`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobKind {
    /// Direct invocation of a single capability without an inner LLM loop.
    Capability { name: String, args: Value },
    /// Autonomous single-layer multi-step reasoning loop targeting `goal`.
    SubTask {
        goal: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<JobBudget>,
    },
}

/// Public descriptor and routing metadata of a background job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// Unique job identifier.
    pub id: JobId,
    /// Execution shape.
    pub kind: JobKind,
    /// Originating conversation channel (`None` for purely internal maintenance jobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// Default target capability scope for unqualified tool calls inside this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SourceId>,
    /// Human- and model-readable status summary.
    pub summary: String,
}

/// Terminal outcome of a background [`Job`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobOutcome {
    /// Job completed successfully with a concise summary and optional output artifacts.
    Completed {
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifacts: Vec<Part>,
    },
    /// Job failed due to an execution, panic, disconnect, or guardrail error.
    Failed { error: String },
    /// Job was explicitly cancelled via `CancelToken`.
    Cancelled,
}

/// Operational guardrails for [`WorkerPool`].
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Default model route/ID used when `JobKind::SubTask.model` is `None`.
    pub default_subtask_model: String,
    /// Optional system prompt prepended to every `SubTask` context.
    pub subtask_system_prompt: Option<String>,
    /// Maximum simultaneously executing background jobs.
    pub max_concurrent_jobs: usize,
    /// Sliding liveness timeout for a capability call with zero `Heartbeat` activity
    /// (`Duration::from_mins(3)` default; `Duration::ZERO` disables idle timeout).
    pub capability_idle_timeout: Duration,
    /// Default optional resource ceilings applied when `JobKind::SubTask.budget` is `None`.
    pub default_budget: JobBudget,
    /// Consecutive identical/oscillating tool-call steps before injecting a corrective warning
    /// (`3` default; `0` disables stuck detection).
    pub stuck_warn_threshold: usize,
    /// Consecutive identical/oscillating tool-call steps before aborting (`5` default).
    pub stuck_abort_threshold: usize,
    /// Maximum inline `Part::Text` bytes before offloading to `BlobStore`.
    pub max_inline_result_bytes: usize,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            default_subtask_model: "worker".to_owned(),
            subtask_system_prompt: None,
            max_concurrent_jobs: 32,
            capability_idle_timeout: Duration::from_mins(3),
            default_budget: JobBudget::default(),
            stuck_warn_threshold: 3,
            stuck_abort_threshold: 5,
            max_inline_result_bytes: 32 * 1024,
        }
    }
}

enum InlineHandoff {
    WaitingInline(oneshot::Sender<JobOutcome>),
    DetachedToBackground,
    ClaimedInline,
}

/// Handle returned when a job is dispatched, supporting race-free adaptive inline waiting.
pub(crate) struct SpawnedJob {
    /// Assigned job descriptor.
    pub(crate) job: Job,
    handoff: Arc<Mutex<InlineHandoff>>,
    inline_rx: oneshot::Receiver<JobOutcome>,
}

impl SpawnedJob {
    /// Waits up to `timeout` (racing `cancel`) for the job to complete inline.
    ///
    /// Returns `Some(outcome)` if the job completed and was claimed inline (suppressing background
    /// `JobFinished` wakeup), or `None` if it was promoted cleanly to asynchronous background execution.
    pub(crate) async fn wait_inline_or_detach(
        mut self,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Option<JobOutcome> {
        if timeout.is_zero() {
            self.promote_to_background();
            return None;
        }

        tokio::select! {
            biased;
            res = &mut self.inline_rx => res.ok(),
            () = cancel.cancelled() => {
                self.promote_to_background_or_claim()
            }
            () = tokio::time::sleep(timeout) => {
                self.promote_to_background_or_claim()
            }
        }
    }

    fn promote_to_background(&self) {
        let mut state = self
            .handoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, InlineHandoff::WaitingInline(_)) {
            *state = InlineHandoff::DetachedToBackground;
        }
    }

    fn promote_to_background_or_claim(&mut self) -> Option<JobOutcome> {
        {
            let mut state = self
                .handoff
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*state, InlineHandoff::WaitingInline(_)) {
                *state = InlineHandoff::DetachedToBackground;
                return None;
            }
        }
        self.inline_rx.try_recv().ok()
    }
}

struct ActiveJobEntry {
    job: Job,
    cancel: CancelToken,
    steer_tx: Option<mpsc::UnboundedSender<String>>,
}

struct ActiveJobsState {
    entries: HashMap<JobId, ActiveJobEntry>,
    snapshot: Arc<[Job]>,
}

impl Default for ActiveJobsState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            snapshot: Arc::from([]),
        }
    }
}

impl ActiveJobsState {
    fn rebuild_snapshot(&mut self) {
        let mut jobs: Vec<Job> = self.entries.values().map(|e| e.job.clone()).collect();
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        self.snapshot = Arc::from(jobs);
    }
}

/// Callback invoked when a background-promoted job reaches its terminal [`JobOutcome`].
pub(crate) type JobFinishCallback = Arc<dyn Fn(Job, JobOutcome) + Send + Sync>;

struct InFlightTaskGuard<'a>(&'a WorkerPool);

impl<'a> InFlightTaskGuard<'a> {
    fn enter(pool: &'a WorkerPool) -> Self {
        pool.in_flight_tasks.fetch_add(1, Ordering::AcqRel);
        Self(pool)
    }
}

impl Drop for InFlightTaskGuard<'_> {
    fn drop(&mut self) {
        if self.0.in_flight_tasks.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.drained.notify_waiters();
        }
    }
}

/// Concurrent execution pool for background `Capability` calls and flat single-layer `SubTask` loops.
pub struct WorkerPool {
    config: WorkerConfig,
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    infer: InferCaller,
    clock: Arc<dyn Clock>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    registry: Arc<CapabilityRegistry>,
    read_blob: Arc<dyn Capability>,
    semaphore: Arc<Semaphore>,
    active: Arc<RwLock<ActiveJobsState>>,
    on_finish: JobFinishCallback,
    root_cancel: CancelToken,
    in_flight_tasks: AtomicUsize,
    drained: Notify,
    next_id: AtomicU64,
}

impl std::fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool")
            .field("active_jobs", &self.active_jobs().len())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

pub(crate) struct WorkerPoolInit {
    pub(crate) config: WorkerConfig,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) infer: InferCaller,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) registry: Arc<CapabilityRegistry>,
    pub(crate) on_finish: JobFinishCallback,
    pub(crate) root_cancel: CancelToken,
}

impl WorkerPool {
    /// `StateStore` key prefix used to track in-flight jobs across unexpected restarts.
    pub const RUNNING_JOB_PREFIX: &'static str = "kernel:job:running:";

    pub(crate) fn new(init: WorkerPoolInit) -> Self {
        let permits = init.config.max_concurrent_jobs.max(1);
        let read_blob: Arc<dyn Capability> =
            Arc::new(ReadBlobCapability::new(init.config.max_inline_result_bytes));
        Self {
            config: init.config,
            events: init.events,
            state: init.state,
            blobs: init.blobs,
            infer: init.infer,
            clock: init.clock,
            telemetry: init.telemetry,
            metrics: init.metrics,
            registry: init.registry,
            read_blob,
            semaphore: Arc::new(Semaphore::new(permits)),
            active: Arc::new(RwLock::new(ActiveJobsState::default())),
            on_finish: init.on_finish,
            root_cancel: init.root_cancel,
            in_flight_tasks: AtomicUsize::new(0),
            drained: Notify::new(),
            next_id: AtomicU64::new(1),
        }
    }

    /// Returns an `O(1)` reference-counted snapshot of all currently running jobs.
    pub fn active_jobs(&self) -> Arc<[Job]> {
        Arc::clone(
            &self
                .active
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot,
        )
    }

    /// Waits until all spawned background job supervisors (and their `StateStore` cleanup steps) finish.
    pub async fn drain(&self) {
        loop {
            if self.in_flight_tasks.load(Ordering::Acquire) == 0 {
                return;
            }
            let notified = self.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight_tasks.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// Sends a mid-flight `steer` instruction to a running `SubTask`.
    pub fn steer(&self, job_id: &JobId, instruction: String) -> Result<()> {
        let state = self
            .active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = state
            .entries
            .get(job_id)
            .ok_or_else(|| KernelError::JobNotFound(job_id.clone()))?;
        let tx = entry
            .steer_tx
            .as_ref()
            .ok_or_else(|| KernelError::JobNotSteerable(job_id.clone()))?;
        tx.send(instruction)
            .map_err(|_| KernelError::JobNotFound(job_id.clone()))
    }

    /// Signals cancellation to an active job.
    pub fn cancel(&self, job_id: &JobId) -> Result<()> {
        let state = self
            .active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = state
            .entries
            .get(job_id)
            .ok_or_else(|| KernelError::JobNotFound(job_id.clone()))?;
        entry.cancel.cancel();
        Ok(())
    }

    /// Scans `StateStore` for leftover `kernel:job:running:*` entries from an unexpected crash or
    /// restart, deletes the stale markers, and emits explicit `Failed` completion notifications.
    pub(crate) async fn recover_interrupted_jobs(&self) -> Result<Vec<Job>> {
        let stale = self.state.scan(Self::RUNNING_JOB_PREFIX, 1024).await?;
        let mut recovered = Vec::with_capacity(stale.len());

        for (key, value) in stale {
            self.state.delete(&key).await?;
            if let Ok(job) = serde_json::from_value::<Job>(value) {
                self.metrics.record_job_terminal(false, false);
                (self.on_finish)(
                    job.clone(),
                    JobOutcome::Failed {
                        error: "interrupted by kernel restart".to_owned(),
                    },
                );
                recovered.push(job);
            }
        }
        Ok(recovered)
    }

    /// Spawns a background job that runs asynchronously and delivers `InterruptKind::JobFinished`
    /// upon completion.
    pub async fn dispatch(
        self: &Arc<Self>,
        kind: JobKind,
        source: Option<Source>,
        target: Option<SourceId>,
    ) -> Result<Job> {
        let spawned = self.spawn_job(kind, source, target).await?;
        let job = spawned.job.clone();
        let noop_cancel = CancelToken::new();
        let _ = spawned
            .wait_inline_or_detach(Duration::ZERO, &noop_cancel)
            .await;
        Ok(job)
    }

    /// Internal job spawn returning a [`SpawnedJob`] handle for adaptive inline short-waiting.
    pub(crate) async fn spawn_job(
        self: &Arc<Self>,
        kind: JobKind,
        source: Option<Source>,
        target: Option<SourceId>,
    ) -> Result<SpawnedJob> {
        if self.root_cancel.is_cancelled() {
            return Err(KernelError::ShuttingDown);
        }

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let job_id = JobId::new(format!("job_{seq:06}"))?;
        let summary = match &kind {
            JobKind::Capability { name, .. } => format!("capability:{name}"),
            JobKind::SubTask { goal, .. } => truncate_summary(goal, 120),
        };
        let resolved_target = target.or_else(|| source.as_ref().map(|src| src.id.clone()));

        let job = Job {
            id: job_id.clone(),
            kind,
            source,
            target: resolved_target,
            summary,
        };

        let state_key = format!("{}{job_id}", Self::RUNNING_JOB_PREFIX);
        self.state.set_typed(&state_key, &job).await?;

        let job_cancel = self.root_cancel.child();
        let (steer_tx, steer_rx) = match &job.kind {
            JobKind::SubTask { .. } => {
                let (tx, rx) = mpsc::unbounded_channel();
                (Some(tx), Some(rx))
            }
            JobKind::Capability { .. } => (None, None),
        };

        {
            let mut active = self
                .active
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.entries.insert(
                job_id,
                ActiveJobEntry {
                    job: job.clone(),
                    cancel: job_cancel.clone(),
                    steer_tx,
                },
            );
            active.rebuild_snapshot();
            self.metrics.set_active_jobs(active.entries.len());
        }

        let (inline_tx, inline_rx) = oneshot::channel();
        let handoff = Arc::new(Mutex::new(InlineHandoff::WaitingInline(inline_tx)));
        self.spawn_supervised_worker(
            job.clone(),
            state_key,
            job_cancel,
            steer_rx,
            Arc::clone(&handoff),
        );

        Ok(SpawnedJob {
            job,
            handoff,
            inline_rx,
        })
    }

    fn spawn_supervised_worker(
        self: &Arc<Self>,
        job: Job,
        state_key: String,
        job_cancel: CancelToken,
        steer_rx: Option<mpsc::UnboundedReceiver<String>>,
        handoff: Arc<Mutex<InlineHandoff>>,
    ) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let _in_flight = InFlightTaskGuard::enter(&pool);
            let _job_cancel_guard = job_cancel.drop_guard();

            let pool_inner = Arc::clone(&pool);
            let job_inner = job.clone();
            let cancel_inner = job_cancel.clone();
            let exec_handle = tokio::spawn(async move {
                pool_inner
                    .execute_job(&job_inner, steer_rx, &cancel_inner)
                    .await
            });

            let outcome = match exec_handle.await {
                Ok(out) => out,
                Err(join_err) if join_err.is_panic() => {
                    pool.telemetry.record(TelemetryEntry::Trace {
                        kind: "worker.job_panicked".to_owned(),
                        payload: json!({ "job_id": job.id }),
                        created_at: pool.clock.now_ms(),
                    });
                    JobOutcome::Failed {
                        error: format!("background job '{}' panicked", job.id),
                    }
                }
                Err(_) => JobOutcome::Cancelled,
            };

            pool.finalize_spawned_job(job, &state_key, &handoff, outcome)
                .await;
        });
    }

    async fn finalize_spawned_job(
        &self,
        job: Job,
        state_key: &str,
        handoff: &Mutex<InlineHandoff>,
        outcome: JobOutcome,
    ) {
        self.metrics.record_job_terminal(
            matches!(outcome, JobOutcome::Completed { .. }),
            matches!(outcome, JobOutcome::Cancelled),
        );

        {
            let mut active = self
                .active
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.entries.remove(&job.id);
            active.rebuild_snapshot();
            self.metrics.set_active_jobs(active.entries.len());
        }

        if let Err(err) = self.state.delete(state_key).await {
            self.telemetry.record(TelemetryEntry::Trace {
                kind: "worker.state_cleanup_error".to_owned(),
                payload: json!({
                    "job_id": job.id,
                    "code": err.code(),
                    "retryable": err.is_retryable(),
                    "message": err.to_string(),
                }),
                created_at: self.clock.now_ms(),
            });
        }

        let notify_background = {
            let mut guard = handoff
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = std::mem::replace(&mut *guard, InlineHandoff::ClaimedInline);
            match prev {
                InlineHandoff::WaitingInline(tx) => match tx.send(outcome) {
                    Ok(()) => None,
                    Err(returned) => {
                        *guard = InlineHandoff::DetachedToBackground;
                        Some(returned)
                    }
                },
                InlineHandoff::DetachedToBackground => {
                    *guard = InlineHandoff::DetachedToBackground;
                    Some(outcome)
                }
                InlineHandoff::ClaimedInline => None,
            }
        };

        if let Some(bg_outcome) = notify_background {
            (self.on_finish)(job, bg_outcome);
        }
    }

    async fn execute_job(
        &self,
        job: &Job,
        steer_rx: Option<mpsc::UnboundedReceiver<String>>,
        cancel: &CancelToken,
    ) -> JobOutcome {
        let Some(Ok(permit)) = cancel
            .run_until_cancelled(Arc::clone(&self.semaphore).acquire_owned())
            .await
        else {
            return JobOutcome::Cancelled;
        };

        let outcome = match &job.kind {
            JobKind::Capability { name, args } => {
                self.run_direct_capability(job, name, args.clone(), cancel)
                    .await
            }
            JobKind::SubTask {
                goal,
                model,
                budget,
            } => {
                let model_name = model
                    .as_deref()
                    .unwrap_or(&self.config.default_subtask_model);
                let resolved_budget = budget.as_ref().map_or_else(
                    || self.config.default_budget.clone(),
                    |b| b.merged_with(&self.config.default_budget),
                );
                self.run_subtask(job, goal, model_name, resolved_budget, steer_rx, cancel)
                    .await
            }
        };

        drop(permit);
        outcome
    }

    async fn append_job_event(&self, job_id: &JobId, kind: EventKind, interrupted: bool) {
        if let Err(err) = self
            .events
            .append(NewEvent::job(job_id.clone(), kind, interrupted))
            .await
        {
            self.telemetry.record(TelemetryEntry::Trace {
                kind: "worker.tape_append_error".to_owned(),
                payload: json!({
                    "job_id": job_id,
                    "code": err.code(),
                    "message": err.to_string(),
                }),
                created_at: self.clock.now_ms(),
            });
        }
    }

    async fn run_direct_capability(
        &self,
        job: &Job,
        name: &str,
        args: Value,
        cancel: &CancelToken,
    ) -> JobOutcome {
        let call_id = format!("direct_{}", job.id);
        let call_kind = EventKind::Assistant(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![CapabilityCall {
                call_id: call_id.clone(),
                name: name.to_owned(),
                target: job.target.clone(),
                args: args.clone(),
            }],
        });
        self.append_job_event(&job.id, call_kind, false).await;

        let cap = if name == ReadBlobCapability::NAME {
            Ok(Arc::clone(&self.read_blob))
        } else {
            self.registry.resolve(name, None, job.target.as_ref())
        };

        let cap = match cap {
            Ok(c) => c,
            Err(err) => {
                self.metrics.record_capability_outcome(true);
                let msg = err.to_string();
                self.append_job_event(
                    &job.id,
                    EventKind::CapabilityResult {
                        call_id,
                        parts: vec![Part::text(msg.clone())],
                        is_error: true,
                    },
                    false,
                )
                .await;
                return JobOutcome::Failed { error: msg };
            }
        };

        let invoke_ctx = InvokeContext::new(
            Some(job.id.clone()),
            job.source.clone(),
            Arc::clone(&self.blobs),
            cancel.child(),
        );

        let exec = execute_capability(
            ExecuteCapabilityParams {
                registry: &self.registry,
                telemetry: &self.telemetry,
                clock: &self.clock,
                metrics: &self.metrics,
                idle_timeout: self.config.capability_idle_timeout,
                max_inline_bytes: self.config.max_inline_result_bytes,
            },
            cap,
            args,
            invoke_ctx,
        )
        .await;

        self.append_job_event(
            &job.id,
            EventKind::CapabilityResult {
                call_id,
                parts: exec.parts.clone(),
                is_error: exec.is_error,
            },
            exec.was_cancelled,
        )
        .await;

        if exec.was_cancelled {
            return JobOutcome::Cancelled;
        }

        if let Some(error) = exec.error_message {
            JobOutcome::Failed { error }
        } else {
            let summary = extract_summary_text(&exec.parts)
                .unwrap_or_else(|| format!("capability '{name}' completed"));
            JobOutcome::Completed {
                summary,
                artifacts: exec.parts,
            }
        }
    }

    fn subtask_capability_specs(&self) -> Vec<CapabilitySpec> {
        let external = self.registry.snapshot();
        let mut specs: Vec<CapabilitySpec> = external
            .iter()
            .filter(|s| s.name != "dispatch" && s.name != "send")
            .cloned()
            .collect();
        if !specs.iter().any(|s| s.name == ReadBlobCapability::NAME) {
            specs.push(self.read_blob.spec().clone());
        }
        specs
    }

    async fn run_subtask(
        &self,
        job: &Job,
        goal: &str,
        model_name: &str,
        budget: JobBudget,
        mut steer_rx: Option<mpsc::UnboundedReceiver<String>>,
        cancel: &CancelToken,
    ) -> JobOutcome {
        let mut ctx = Context::default();
        if let Some(sys) = &self.config.subtask_system_prompt {
            ctx.system.push(Part::text(sys.clone()));
        }

        let goal_kind = EventKind::User {
            parts: vec![Part::text(goal)],
        };
        if let Err(err) = self
            .events
            .append(NewEvent::job(job.id.clone(), goal_kind.clone(), false))
            .await
        {
            return JobOutcome::Failed {
                error: err.to_string(),
            };
        }
        ctx.items.push(goal_kind);

        // SubTask mounts external capabilities + built-in `read_blob` (never `dispatch` or `send`).
        let specs = self.subtask_capability_specs();
        let caller = format!("job:{}", job.id);
        let affinity = job.target.clone();
        let registry = &self.registry;
        let read_blob = &self.read_blob;
        let resolver = |call: &CapabilityCall| -> Result<Arc<dyn Capability>> {
            if call.name == ReadBlobCapability::NAME {
                return Ok(Arc::clone(read_blob));
            }
            if call.name == "dispatch" || call.name == "send" {
                return Err(KernelError::CapabilityNotFound {
                    name: call.name.clone(),
                    target: call.target.clone(),
                });
            }
            registry.resolve(&call.name, call.target.as_ref(), affinity.as_ref())
        };

        let noop_delta = |_: InferDelta<'_>| {};
        let noop_event = |_: &proto::event::Event| {};
        let noop_usage = |_: &Usage| {};
        let res = execute_turn(
            TurnParams {
                caller: &caller,
                model: model_name,
                job_id: Some(job.id.clone()),
                source: None,
                budget,
                capability_idle_timeout: self.config.capability_idle_timeout,
                stuck_warn_threshold: self.config.stuck_warn_threshold,
                stuck_abort_threshold: self.config.stuck_abort_threshold,
                max_inline_bytes: self.config.max_inline_result_bytes,
                capability_specs: &specs,
                resolve_capability: &resolver,
                infer: &self.infer,
                registry: &self.registry,
                events: self.events.as_ref(),
                blobs: &self.blobs,
                telemetry: &self.telemetry,
                clock: &self.clock,
                metrics: &self.metrics,
                on_delta: &noop_delta,
                on_event: &noop_event,
                on_usage: &noop_usage,
            },
            &mut ctx,
            steer_rx.as_mut(),
            cancel,
        )
        .await;

        match res {
            Ok(TurnOutcome::Completed { final_event }) => {
                let artifacts = match final_event.kind {
                    EventKind::Assistant(turn) => turn.parts,
                    _ => Vec::new(),
                };
                let summary = extract_summary_text(&artifacts)
                    .unwrap_or_else(|| "subtask completed".to_owned());
                JobOutcome::Completed { summary, artifacts }
            }
            Ok(TurnOutcome::Interrupted { .. }) | Err(KernelError::Cancelled) => {
                JobOutcome::Cancelled
            }
            Err(err) => JobOutcome::Failed {
                error: err.to_string(),
            },
        }
    }
}

fn extract_summary_text(parts: &[Part]) -> Option<String> {
    parts.iter().find_map(|p| match p {
        Part::Text { text } if !text.trim().is_empty() => Some(truncate_summary(text, 240)),
        _ => None,
    })
}

fn truncate_summary(text: &str, max_bytes: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= max_bytes {
        trimmed.to_owned()
    } else {
        let end = trimmed.floor_char_boundary(max_bytes);
        format!("{}...", &trimmed[..end])
    }
}
