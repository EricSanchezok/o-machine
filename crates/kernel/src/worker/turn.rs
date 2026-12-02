// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `execute_capability`, `execute_turn`, UTF-8-safe blob offloading, and `read_blob`.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use proto::capability::{CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, Event, EventKind, Part, Source};
use proto::{BlobId, JobId, Value};
use serde_json::json;
use tokio::sync::mpsc;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, InferCaller, InferDelta, InferRequest};
use crate::store::{BlobStore, EventStore, NewEvent, pin_event_blobs};
use crate::telemetry::{RuntimeMetrics, Usage};
use crate::worker::registry::{Capability, CapabilityRegistry, InvokeContext};

/// Built-in slice-reading capability over [`BlobStore`] mounted on both Foreground and `SubTask`.
pub(crate) struct ReadBlobCapability {
    spec: CapabilitySpec,
    max_slice_bytes: usize,
}

impl ReadBlobCapability {
    /// Canonical capability name.
    pub(crate) const NAME: &'static str = "read_blob";

    /// Constructs a [`ReadBlobCapability`] capping single-read slices at `max_slice_bytes`.
    pub(crate) fn new(max_slice_bytes: usize) -> Self {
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
        let raw_id = args
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| KernelError::InvalidArgument("missing string field 'id'".to_owned()))?;
        let id = BlobId::new(raw_id)?;

        let raw_offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let requested_limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.max_slice_bytes);
        let limit = requested_limit.clamp(1, self.max_slice_bytes);

        let meta = ctx.blobs.head(&id).await?;
        if is_known_binary_mime(&meta.mime) {
            return Ok(vec![Part::text(format!(
                "[binary blob id={id} mime={} total_bytes={}]",
                meta.mime, meta.size_bytes
            ))]);
        }

        read_utf8_blob_slice(
            ctx.blobs.as_ref(),
            &id,
            meta.size_bytes,
            &meta.mime,
            raw_offset,
            limit,
        )
        .await
    }
}

fn is_known_binary_mime(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or("").trim();
    let lower = essence.to_ascii_lowercase();
    lower.starts_with("image/")
        || lower.starts_with("audio/")
        || lower.starts_with("video/")
        || matches!(
            lower.as_str(),
            "application/pdf"
                | "application/octet-stream"
                | "application/zip"
                | "application/gzip"
                | "application/wasm"
        )
}

async fn read_utf8_blob_slice(
    blobs: &dyn BlobStore,
    id: &BlobId,
    total_bytes: u64,
    mime: &str,
    raw_offset: u64,
    limit: usize,
) -> Result<Vec<Part>> {
    let clamped_offset = raw_offset.min(total_bytes);
    let fetch_start = clamped_offset.saturating_sub(3);
    let backtrack = usize::try_from(clamped_offset - fetch_start).unwrap_or(0);
    let fetch_len = backtrack.saturating_add(limit).saturating_add(4);

    let window = blobs.get_range(id, fetch_start, fetch_len).await?;
    let mut rel_start = backtrack.min(window.len());
    while rel_start > 0 && (window[rel_start] & 0b1100_0000) == 0b1000_0000 {
        rel_start -= 1;
    }

    let candidate = &window[rel_start..];
    let valid_str = match std::str::from_utf8(candidate) {
        Ok(s) => s,
        Err(err) if err.error_len().is_none() => {
            match std::str::from_utf8(&candidate[..err.valid_up_to()]) {
                Ok(prefix) => prefix,
                Err(_) => {
                    return Ok(vec![Part::text(format!(
                        "[binary blob id={id} mime={mime} total_bytes={total_bytes}]"
                    ))]);
                }
            }
        }
        Err(_) => {
            return Ok(vec![Part::text(format!(
                "[binary blob id={id} mime={mime} total_bytes={total_bytes}]"
            ))]);
        }
    };

    let slice_len = valid_str.floor_char_boundary(limit.min(valid_str.len()));
    let slice = &valid_str[..slice_len];
    let abs_start = fetch_start.saturating_add(u64::try_from(rel_start).unwrap_or(0));
    let abs_end = abs_start.saturating_add(u64::try_from(slice_len).unwrap_or(0));

    Ok(vec![Part::text(format!(
        "[blob {id} utf8 bytes {abs_start}..{abs_end} of {total_bytes}]\n{slice}"
    ))])
}

/// Offloads any `Part::Text` exceeding `max_inline_bytes` into ephemeral [`BlobStore`] storage,
/// replacing it with UTF-8-safe head/tail previews and the resulting `BlobId`.
pub(crate) async fn offload_oversized_parts(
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

/// Converged result of a single metered, lease-protected, size-bounded capability invocation.
#[derive(Debug, Clone)]
pub(crate) struct CapabilityExecOutcome {
    pub(crate) parts: Vec<Part>,
    pub(crate) is_error: bool,
    pub(crate) was_cancelled: bool,
    pub(crate) error_message: Option<String>,
}

/// Acquires ordered `Resource` leases, invokes `capability`, offloads oversized UTF-8 text to
/// `BlobStore`, and updates `RuntimeMetrics` (`capability_calls_total` / `capability_errors_total`).
pub(crate) async fn execute_capability(
    registry: &CapabilityRegistry,
    metrics: &RuntimeMetrics,
    capability: &dyn Capability,
    args: Value,
    ctx: InvokeContext,
    max_inline_bytes: usize,
) -> Result<CapabilityExecOutcome> {
    let blobs = Arc::clone(&ctx.blobs);
    match registry.invoke_with_leases(capability, args, ctx).await {
        Ok(raw_parts) => {
            metrics.record_capability_outcome(false);
            let bounded =
                offload_oversized_parts(raw_parts, blobs.as_ref(), max_inline_bytes).await?;
            Ok(CapabilityExecOutcome {
                parts: bounded,
                is_error: false,
                was_cancelled: false,
                error_message: None,
            })
        }
        Err(KernelError::Cancelled) => Ok(CapabilityExecOutcome {
            parts: vec![Part::text("cancelled")],
            is_error: true,
            was_cancelled: true,
            error_message: None,
        }),
        Err(err) => {
            metrics.record_capability_outcome(true);
            let msg = err.to_string();
            Ok(CapabilityExecOutcome {
                parts: vec![Part::text(msg.clone())],
                is_error: true,
                was_cancelled: false,
                error_message: Some(msg),
            })
        }
    }
}

/// Converged result of executing [`execute_turn`].
#[derive(Debug, Clone)]
pub(crate) enum TurnOutcome {
    /// Model finished without pending tool calls and committed `final_event`.
    Completed { final_event: Event },
    /// Turn was preempted via `CancelToken` (`partial_event` is `Some` iff content was emitted).
    Interrupted { partial_event: Option<Event> },
}

/// Internal wiring parameters for [`execute_turn`].
pub(crate) struct TurnParams<'a> {
    pub(crate) caller: &'a str,
    pub(crate) model: &'a str,
    pub(crate) job_id: Option<JobId>,
    pub(crate) source: Option<Source>,
    pub(crate) max_steps: usize,
    pub(crate) max_inline_bytes: usize,
    pub(crate) capability_specs: &'a [CapabilitySpec],
    pub(crate) resolve_capability:
        &'a (dyn Fn(&CapabilityCall) -> Result<Arc<dyn Capability>> + Send + Sync),
    pub(crate) infer: &'a InferCaller,
    pub(crate) registry: &'a CapabilityRegistry,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) blobs: &'a Arc<dyn BlobStore>,
    pub(crate) metrics: &'a RuntimeMetrics,
    pub(crate) on_delta: &'a (dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    pub(crate) on_event: &'a (dyn Fn(&Event) + Send + Sync),
    pub(crate) on_usage: &'a (dyn Fn(&Usage) + Send + Sync),
}

/// Executes a bounded `1..=max_steps` cycle (`infer_step` -> `execute_capability` -> tape append -> `steer` drain).
pub(crate) async fn execute_turn(
    params: TurnParams<'_>,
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
            .infer
            .infer_step(params.caller, req, cancel, params.on_delta)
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

        (params.on_usage)(&outcome.usage);

        if outcome.is_cancelled() || cancel.is_cancelled() {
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
            let partial_ev = commit_turn_event(&params, ctx, partial_kind, true).await?;
            return Ok(TurnOutcome::Interrupted {
                partial_event: Some(partial_ev),
            });
        }

        let calls = outcome.turn.calls.clone();
        let assistant_ev =
            commit_turn_event(&params, ctx, EventKind::Assistant(outcome.turn), false).await?;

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

async fn commit_turn_event(
    params: &TurnParams<'_>,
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
    params: &TurnParams<'_>,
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

        let exec = match (params.resolve_capability)(&call) {
            Ok(cap) => {
                execute_capability(
                    params.registry,
                    params.metrics,
                    cap.as_ref(),
                    call.args.clone(),
                    invoke_ctx,
                    params.max_inline_bytes,
                )
                .await?
            }
            Err(err) => {
                params.metrics.record_capability_outcome(true);
                CapabilityExecOutcome {
                    parts: vec![Part::text(err.to_string())],
                    is_error: true,
                    was_cancelled: false,
                    error_message: Some(err.to_string()),
                }
            }
        };

        let was_cancelled = exec.was_cancelled && cancel.is_cancelled();
        let result_kind = EventKind::CapabilityResult {
            call_id: call.call_id,
            parts: exec.parts,
            is_error: exec.is_error,
        };
        let result_ev = commit_turn_event(params, ctx, result_kind, was_cancelled).await?;
        if was_cancelled {
            return Ok(Some(result_ev));
        }
    }
    Ok(None)
}

async fn drain_steer_messages(
    params: &TurnParams<'_>,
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
