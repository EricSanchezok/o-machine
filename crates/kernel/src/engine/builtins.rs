// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Foreground-exclusive orchestration capabilities (`dispatch`, `steer`, `cancel`, `send`).
//!
//! Note: the 5th built-in capability (`read_blob`) is shared between Foreground and background
//! `SubTask` workers and therefore lives in `crate::worker`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::{JobId, SourceId, Value};
use serde_json::json;

use crate::engine::gateway::Gateway;
use crate::error::{KernelError, Result};
use crate::store::{EventStore, NewEvent, pin_event_blobs};
use crate::worker::{Capability, InvokeContext, JobKind, JobOutcome, WorkerPool};

/// Built-in `dispatch` capability supporting adaptive inline short-waiting before background promotion.
pub(crate) struct DispatchCapability {
    spec: CapabilitySpec,
    workers: Arc<WorkerPool>,
    inline_wait: Duration,
}

impl DispatchCapability {
    /// Canonical capability name.
    pub(crate) const NAME: &'static str = "dispatch";

    /// Creates the `dispatch` capability.
    pub(crate) fn new(workers: Arc<WorkerPool>, inline_wait: Duration) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Dispatch a direct capability invocation or an autonomous single-layer SubTask"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["kind"],
                    "properties": {
                        "kind": {
                            "type": "object",
                            "description": "JobKind tagged by 'type' ('capability' or 'sub_task')"
                        },
                        "target": {
                            "type": "string",
                            "description": "Optional target node SourceId"
                        }
                    }
                }),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            workers,
            inline_wait,
        }
    }
}

#[async_trait]
impl Capability for DispatchCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let kind_val = args
            .get("kind")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'kind'".to_owned()))?;
        let kind: JobKind = serde_json::from_value(kind_val)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'kind': {e}")))?;

        let target = match args.get("target") {
            Some(Value::String(raw)) => Some(SourceId::new(raw)?),
            Some(Value::Null) | None => None,
            _ => {
                return Err(KernelError::InvalidArgument(
                    "field 'target' must be a string".to_owned(),
                ));
            }
        };

        let spawned = self.workers.spawn_job(kind, ctx.source, target).await?;
        let job_id = spawned.job.id.clone();

        match spawned
            .wait_inline_or_detach(self.inline_wait, &ctx.cancel)
            .await
        {
            Some(JobOutcome::Completed { summary, artifacts }) => {
                if artifacts.is_empty() {
                    Ok(vec![Part::text(summary)])
                } else {
                    Ok(artifacts)
                }
            }
            Some(JobOutcome::Failed { error }) => Err(KernelError::CapabilityFailed(error)),
            Some(JobOutcome::Cancelled) => Err(KernelError::Cancelled),
            None => Ok(vec![Part::text(
                json!({
                    "job_id": job_id,
                    "status": "running_in_background"
                })
                .to_string(),
            )]),
        }
    }
}

/// Built-in `steer` capability injecting mid-flight instructions into an active `SubTask`.
pub(crate) struct SteerCapability {
    spec: CapabilitySpec,
    workers: Arc<WorkerPool>,
}

impl SteerCapability {
    /// Canonical capability name.
    pub(crate) const NAME: &'static str = "steer";

    /// Creates the `steer` capability.
    pub(crate) fn new(workers: Arc<WorkerPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Send a mid-flight corrective instruction to a running SubTask"
                    .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["job_id", "instruction"],
                    "properties": {
                        "job_id": { "type": "string" },
                        "instruction": { "type": "string" }
                    }
                }),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            workers,
        }
    }
}

#[async_trait]
impl Capability for SteerCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        let raw_id = args
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string 'job_id'".to_owned()))?;
        let job_id = JobId::new(raw_id)?;

        let instruction = args
            .get("instruction")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string 'instruction'".to_owned()))?
            .to_owned();

        self.workers.steer(&job_id, instruction)?;
        Ok(vec![Part::text(
            json!({ "job_id": job_id, "status": "steered" }).to_string(),
        )])
    }
}

/// Built-in `cancel` capability terminating a running background job.
pub(crate) struct CancelCapability {
    spec: CapabilitySpec,
    workers: Arc<WorkerPool>,
}

impl CancelCapability {
    /// Canonical capability name.
    pub(crate) const NAME: &'static str = "cancel";

    /// Creates the `cancel` capability.
    pub(crate) fn new(workers: Arc<WorkerPool>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Cancel a running background job by job_id".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["job_id"],
                    "properties": {
                        "job_id": { "type": "string" }
                    }
                }),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            workers,
        }
    }
}

#[async_trait]
impl Capability for CancelCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, _ctx: InvokeContext) -> Result<Vec<Part>> {
        let raw_id = args
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string 'job_id'".to_owned()))?;
        let job_id = JobId::new(raw_id)?;

        self.workers.cancel(&job_id)?;
        Ok(vec![Part::text(
            json!({ "job_id": job_id, "status": "cancelling" }).to_string(),
        )])
    }
}

/// Built-in `send` capability delivering proactive messages to a target external `Source`.
pub(crate) struct SendCapability {
    spec: CapabilitySpec,
    events: Arc<dyn EventStore>,
    gateway: Arc<Gateway>,
}

impl SendCapability {
    /// Canonical capability name.
    pub(crate) const NAME: &'static str = "send";

    /// Creates the `send` capability.
    pub(crate) fn new(events: Arc<dyn EventStore>, gateway: Arc<Gateway>) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description:
                    "Deliver a main-timeline message to a specified external channel Source"
                        .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["target", "parts"],
                    "properties": {
                        "target": { "type": "object", "description": "Destination Source" },
                        "parts": { "type": "array", "description": "Message Part array" }
                    }
                }),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            events,
            gateway,
        }
    }
}

#[async_trait]
impl Capability for SendCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let target_val = args
            .get("target")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'target'".to_owned()))?;
        let target: Source = serde_json::from_value(target_val)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'target': {e}")))?;

        let parts_val = args
            .get("parts")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing field 'parts'".to_owned()))?;
        let parts: Vec<Part> = serde_json::from_value(parts_val)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'parts': {e}")))?;

        if parts.is_empty() {
            return Err(KernelError::InvalidArgument(
                "'parts' must not be empty".to_owned(),
            ));
        }

        let kind = EventKind::Assistant(AssistantTurn {
            parts,
            reasoning: Vec::new(),
            calls: Vec::new(),
        });

        // Strict pin-before-append invariant on `Timeline::Main`.
        pin_event_blobs(ctx.blobs.as_ref(), &kind).await?;

        let event = self
            .events
            .append(NewEvent::main(Some(target.clone()), kind, false))
            .await?
            .into_event();

        let delivered_sessions = self.gateway.push_event(&event);

        Ok(vec![Part::text(
            json!({
                "event_id": event.id,
                "delivered_to": target.id,
                "delivered_sessions": delivered_sessions,
            })
            .to_string(),
        )])
    }
}
