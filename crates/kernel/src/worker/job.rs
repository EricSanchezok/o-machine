// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Background `Job` domain descriptors, `WorkerConfig`, and race-free adaptive inline handoff.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use proto::event::{Part, Source};
use proto::{JobId, SourceId, Value};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::cancel::CancelToken;
use crate::worker::guard::JobBudget;

/// Execution shape of a background unit in [`super::pool::WorkerPool`].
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

/// Operational guardrails for [`super::pool::WorkerPool`].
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

enum InlineHandoffState {
    WaitingInline(oneshot::Sender<JobOutcome>),
    DetachedToBackground,
    ClaimedInline,
}

/// Worker-side terminal outcome sink paired with [`SpawnedJob`].
#[derive(Clone)]
pub(super) struct JobHandoff(Arc<Mutex<InlineHandoffState>>);

impl JobHandoff {
    /// Delivers `outcome` to the inline waiter if still waiting; otherwise returns `Some(outcome)`
    /// so the pool fires its background completion callback.
    pub(super) fn deliver(&self, outcome: JobOutcome) -> Option<JobOutcome> {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::mem::replace(&mut *guard, InlineHandoffState::ClaimedInline);
        match prev {
            InlineHandoffState::WaitingInline(tx) => match tx.send(outcome) {
                Ok(()) => None,
                Err(returned) => {
                    *guard = InlineHandoffState::DetachedToBackground;
                    Some(returned)
                }
            },
            InlineHandoffState::DetachedToBackground => {
                *guard = InlineHandoffState::DetachedToBackground;
                Some(outcome)
            }
            InlineHandoffState::ClaimedInline => None,
        }
    }
}

/// Handle returned when a job is dispatched, supporting race-free adaptive inline waiting.
pub(crate) struct SpawnedJob {
    /// Assigned job descriptor.
    pub(crate) job: Job,
    handoff: Arc<Mutex<InlineHandoffState>>,
    inline_rx: oneshot::Receiver<JobOutcome>,
}

impl SpawnedJob {
    pub(super) fn pair(job: Job) -> (Self, JobHandoff) {
        let (inline_tx, inline_rx) = oneshot::channel();
        let handoff = Arc::new(Mutex::new(InlineHandoffState::WaitingInline(inline_tx)));
        let sink = JobHandoff(Arc::clone(&handoff));
        (
            Self {
                job,
                handoff,
                inline_rx,
            },
            sink,
        )
    }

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
            () = cancel.cancelled() => self.promote_to_background_or_claim(),
            () = tokio::time::sleep(timeout) => self.promote_to_background_or_claim(),
        }
    }

    fn promote_to_background(&self) {
        let mut state = self
            .handoff
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, InlineHandoffState::WaitingInline(_)) {
            *state = InlineHandoffState::DetachedToBackground;
        }
    }

    fn promote_to_background_or_claim(&mut self) -> Option<JobOutcome> {
        {
            let mut state = self
                .handoff
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(*state, InlineHandoffState::WaitingInline(_)) {
                *state = InlineHandoffState::DetachedToBackground;
                return None;
            }
        }
        self.inline_rx.try_recv().ok()
    }
}
