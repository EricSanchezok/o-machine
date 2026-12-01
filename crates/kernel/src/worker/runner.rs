// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared isomorphic turn loop, UTF-8-safe oversized output offloading, and `read_blob` capability.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Event, EventKind, Part, Source};
use proto::{JobId, SourceId, Value};
use serde_json::json;
use tokio::sync::mpsc;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, DeltaHandler, InferRequest, Oracle};
use crate::store::{BlobStore, EventStore, NewEvent, pin_event_blobs};
use crate::telemetry::{Telemetry, TelemetryEntry};
use crate::worker::registry::{Capability, CapabilityRegistry, InvokeContext};

/// Built-in slice-reading capability over [`BlobStore`] mounted on both Foreground and `SubTask`.
pub struct ReadBlobCapability {
    spec: CapabilitySpec,
    max_slice_bytes: usize,
}

impl ReadBlobCapability {
    /// Canonical capability name.
    pub const NAME: &'static str = "read_blob";

    /// Constructs a [`ReadBlobCapability`] capping single-read slices at `max_slice_bytes`.
    pub fn new(max_slice_bytes: usize) -> Self {
        Self {
            spec: CapabilitySpec {
                name: Self::NAME.to_owned(),
                description: "Read a byte-bounded UTF-8 slice or metadata summary from BlobStore"
                    .to_owned(),
                params_schema: json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string", "description": "Target BlobId" },
                        "offset": { "type": "integer", "minimum": 0 },
                        "limit": { "type": "integer", "minimum": 1 }
                    }
                }),
                scope: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
            },
            max_slice_bytes: max_slice_bytes.max(256),
        }
    }
}

#[async_trait]
impl Capability for ReadBlobCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, args: Value, ctx: InvokeContext) -> Result<Vec<Part>> {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string field 'id'".to_owned()))?;

        let raw_offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let offset = usize::try_from(raw_offset).unwrap_or(usize::MAX);

        let requested_limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.max_slice_bytes);
        let limit = requested_limit.clamp(1, self.max_slice_bytes);

        let blob = ctx.blobs.get(id).await?;
        let total = blob.bytes.len();

        if let Ok(text) = std::str::from_utf8(&blob.bytes) {
            let start = text.floor_char_boundary(offset.min(total));
            let end = text.floor_char_boundary(start.saturating_add(limit).min(total));
            let slice = &text[start..end];
            Ok(vec![Part::text(format!(
                "[blob {id} utf8 bytes {start}..{end} of {total}]\n{slice}"
            ))])
        } else {
            Ok(vec![Part::text(format!(
                "[binary blob id={id} mime={} total_bytes={total}]",
                blob.mime
            ))])
        }
    }
}

/// Offloads any `Part::Text` exceeding `max_inline_bytes` into ephemeral [`BlobStore`] storage,
/// replacing it with UTF-8-safe head/tail previews and the resulting `BlobId`.
pub async fn offload_oversized_parts(
    parts: Vec<Part>,
    blobs: &dyn BlobStore,
    max_inline_bytes: usize,
) -> Result<Vec<Part>> {
    if max_inline_bytes == 0 {
        return Ok(parts);
    }

    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            Part::Text { text } if text.len() > max_inline_bytes => {
                let total_bytes = text.len();
                let preview_budget = (max_inline_bytes / 4).clamp(32, 4096);
                let head_end = text.floor_char_boundary(preview_budget.min(total_bytes));
                let tail_start = text
                    .ceil_char_boundary(total_bytes.saturating_sub(preview_budget))
                    .max(head_end);

                let head = text[..head_end].to_owned();
                let tail = text[tail_start..].to_owned();
                let blob_id = blobs
                    .put(BlobData::new(
                        "text/plain; charset=utf-8",
                        None,
                        Bytes::from(text.into_bytes()),
                    ))
                    .await?;

                out.push(Part::text(format!(
                    "[oversized output offloaded to ephemeral blob id={blob_id} total_bytes={total_bytes}; call read_blob to inspect slices]\n--- head (0..{head_end}) ---\n{head}\n--- tail ({tail_start}..{total_bytes}) ---\n{tail}"
                )));
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

/// Converged result of executing [`run_turn_loop`].
#[derive(Debug, Clone)]
pub enum TurnOutcome {
    /// Model finished without pending tool calls and committed `final_event`.
    Completed { final_event: Event },
    /// Loop was preempted via `CancelToken` (`partial_event` is `Some` iff visible/reasoning content was emitted).
    Interrupted { partial_event: Option<Event> },
}

/// Wiring parameters for an execution of [`run_turn_loop`].
pub struct TurnLoopParams<'a> {
    /// Attribution label recorded in `TelemetryEntry::Usage` (e.g. `"foreground"` or `"job:..."`).
    pub caller: &'a str,
    /// Model route alias or explicit model ID.
    pub model: &'a str,
    /// `None` for `Timeline::Main`; `Some(job_id)` for `Timeline::Job`.
    pub job_id: Option<JobId>,
    /// External channel attribution for `Timeline::Main` events (`None` for `SubTask` sub-tapes).
    pub source: Option<Source>,
    /// Default target node scope when resolving unqualified capability calls.
    pub affinity_target: Option<SourceId>,
    /// Maximum model inference steps allowed before failing with `KernelError::BudgetExceeded`.
    pub max_steps: usize,
    /// Maximum inline `Part::Text` bytes allowed in `CapabilityResult` before offloading to `BlobStore`.
    pub max_inline_bytes: usize,
    /// Tool declarations exposed to `Oracle::infer`.
    pub capability_specs: &'a [CapabilitySpec],
    /// Capability resolver function mapping a `CapabilityCall` to its executable `Capability`.
    pub resolve_capability:
        &'a (dyn Fn(&CapabilityCall) -> Result<Arc<dyn Capability>> + Send + Sync),
    /// Shared `CapabilityRegistry` providing `LeaseManager` coordination.
    pub registry: &'a CapabilityRegistry,
    /// Authoritative event store.
    pub events: &'a dyn EventStore,
    /// Shared multimodal/offload blob store.
    pub blobs: &'a Arc<dyn BlobStore>,
    /// Non-blocking telemetry sink.
    pub telemetry: &'a dyn Telemetry,
    /// Streaming `Oracle` implementation.
    pub oracle: &'a dyn Oracle,
    /// Streaming delta callback.
    pub on_delta: &'a DeltaHandler<'a>,
    /// Hook notified immediately whenever an `Event` is committed to `EventStore`.
    pub on_event: &'a (dyn Fn(&Event) + Send + Sync),
}

/// Shared multi-step inference-and-capability loop powering both Foreground and `SubTask` execution.
pub async fn run_turn_loop(
    params: TurnLoopParams<'_>,
    ctx: &mut Context,
    mut steer_rx: Option<&mut mpsc::UnboundedReceiver<String>>,
    cancel: &CancelToken,
) -> Result<TurnOutcome> {
    for _step in 0..params.max_steps {
        if cancel.is_cancelled() {
            return Ok(TurnOutcome::Interrupted {
                partial_event: None,
            });
        }

        let req = InferRequest {
            model: params.model,
            context: ctx,
            capabilities: params.capability_specs,
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            extra: None,
        };

        let outcome = match params
            .oracle
            .infer(req, params.blobs.as_ref(), cancel, params.on_delta)
            .await
        {
            Ok(out) => out,
            Err(KernelError::Cancelled) => {
                return Ok(TurnOutcome::Interrupted {
                    partial_event: None,
                });
            }
            Err(err) => return Err(err),
        };

        params.telemetry.record(TelemetryEntry::Usage {
            caller: params.caller.to_owned(),
            usage: outcome.usage,
        });

        if outcome.interrupted || cancel.is_cancelled() {
            if outcome.turn.parts.is_empty() && outcome.turn.reasoning.is_empty() {
                return Ok(TurnOutcome::Interrupted {
                    partial_event: None,
                });
            }
            let partial_kind = EventKind::Assistant(AssistantTurn {
                parts: outcome.turn.parts,
                reasoning: outcome.turn.reasoning,
                calls: Vec::new(),
            });
            let partial_ev = commit_loop_event(&params, ctx, partial_kind, true).await?;
            return Ok(TurnOutcome::Interrupted {
                partial_event: Some(partial_ev),
            });
        }

        let calls = outcome.turn.calls.clone();
        let assistant_ev =
            commit_loop_event(&params, ctx, EventKind::Assistant(outcome.turn), false).await?;

        if calls.is_empty() {
            return Ok(TurnOutcome::Completed {
                final_event: assistant_ev,
            });
        }

        if let Some(cancelled_ev) = execute_step_calls(&params, ctx, calls, cancel).await? {
            return Ok(TurnOutcome::Interrupted {
                partial_event: Some(cancelled_ev),
            });
        }

        if let Some(rx) = steer_rx.as_deref_mut() {
            drain_steer_messages(&params, ctx, rx).await?;
        }
    }

    let job_id = match params.job_id {
        Some(id) => id,
        None => JobId::new("foreground")?,
    };
    Err(KernelError::BudgetExceeded {
        job_id,
        reason: format!("exceeded max_steps ({})", params.max_steps),
    })
}

async fn commit_loop_event(
    params: &TurnLoopParams<'_>,
    ctx: &mut Context,
    kind: EventKind,
    interrupted: bool,
) -> Result<Event> {
    if params.job_id.is_none() {
        pin_event_blobs(params.blobs.as_ref(), &kind).await?;
    }
    let event = params
        .events
        .append(NewEvent {
            job_id: params.job_id.clone(),
            source: params.source.clone(),
            kind: kind.clone(),
            interrupted,
            idempotency_key: None,
        })
        .await?
        .into_event();
    ctx.items.push(kind);
    (params.on_event)(&event);
    Ok(event)
}

async fn execute_step_calls(
    params: &TurnLoopParams<'_>,
    ctx: &mut Context,
    calls: Vec<CapabilityCall>,
    cancel: &CancelToken,
) -> Result<Option<Event>> {
    for call in calls {
        let invoke_ctx = InvokeContext {
            job_id: params.job_id.clone(),
            source: params.source.clone(),
            blobs: Arc::clone(params.blobs),
            cancel: cancel.child(),
        };

        let exec_result = match (params.resolve_capability)(&call) {
            Ok(cap) => {
                params
                    .registry
                    .invoke_with_leases(cap.as_ref(), call.args.clone(), invoke_ctx)
                    .await
            }
            Err(err) => Err(err),
        };

        let (parts, is_error, was_cancelled) = match exec_result {
            Ok(raw_parts) => {
                let bounded = offload_oversized_parts(
                    raw_parts,
                    params.blobs.as_ref(),
                    params.max_inline_bytes,
                )
                .await?;
                (bounded, false, false)
            }
            Err(KernelError::Cancelled) if cancel.is_cancelled() => {
                (vec![Part::text("cancelled")], true, true)
            }
            Err(err) => (vec![Part::text(err.to_string())], true, false),
        };

        let result_kind = EventKind::CapabilityResult {
            call_id: call.call_id,
            parts,
            is_error,
        };
        let result_ev = commit_loop_event(params, ctx, result_kind, was_cancelled).await?;
        if was_cancelled {
            return Ok(Some(result_ev));
        }
    }
    Ok(None)
}

async fn drain_steer_messages(
    params: &TurnLoopParams<'_>,
    ctx: &mut Context,
    rx: &mut mpsc::UnboundedReceiver<String>,
) -> Result<()> {
    while let Ok(instruction) = rx.try_recv() {
        let trimmed = instruction.trim();
        if trimmed.is_empty() {
            continue;
        }
        let steer_kind = EventKind::User {
            parts: vec![Part::text(trimmed)],
        };
        let steer_ev = params
            .events
            .append(NewEvent {
                job_id: params.job_id.clone(),
                source: None,
                kind: steer_kind.clone(),
                interrupted: false,
                idempotency_key: None,
            })
            .await?
            .into_event();
        ctx.items.push(steer_kind);
        (params.on_event)(&steer_ev);
    }
    Ok(())
}
