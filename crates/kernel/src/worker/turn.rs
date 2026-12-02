// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `execute_capability` and isomorphic `execute_turn` with concurrent tool batching,
//! strict 1:1 `call_id` pairing, sliding idle watchdogs, `JobBudget`, and `StuckDetector`.

use std::sync::Arc;
use std::time::Duration;

use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use proto::{JobId, Value};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, InferCaller, InferDelta, InferOutcome, InferRequest};
use crate::store::{BlobStore, EventStore, NewEvent, pin_event_blobs};
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};
use crate::worker::guard::{
    BudgetTracker, JobBudget, StuckDetector, StuckVerdict, run_with_idle_timeout,
};
use crate::worker::offload::offload_oversized_parts;
use crate::worker::registry::{Capability, CapabilityRegistry, InvokeContext};

/// Converged result of a single metered, lease-protected, panic- and timeout-guarded capability call.
#[derive(Debug, Clone)]
pub(super) struct CapabilityExecOutcome {
    pub(super) parts: Vec<Part>,
    pub(super) is_error: bool,
    pub(super) was_cancelled: bool,
    pub(super) error_message: Option<String>,
}

/// Shared execution dependencies for [`execute_capability`].
#[derive(Clone, Copy)]
pub(super) struct ExecuteCapabilityParams<'a> {
    pub(super) registry: &'a Arc<CapabilityRegistry>,
    pub(super) telemetry: &'a Arc<dyn Telemetry>,
    pub(super) clock: &'a Arc<dyn Clock>,
    pub(super) metrics: &'a Arc<RuntimeMetrics>,
    pub(super) idle_timeout: Duration,
    pub(super) max_inline_bytes: usize,
}

/// Acquires ordered `Resource` leases, executes `capability` inside a supervised panic-safe task
/// guarded by a sliding `idle_timeout` watchdog, offloads oversized UTF-8 outputs, and updates metrics.
pub(super) async fn execute_capability(
    params: ExecuteCapabilityParams<'_>,
    capability: Arc<dyn Capability>,
    args: Value,
    ctx: InvokeContext,
) -> CapabilityExecOutcome {
    let cap_name = capability.spec().name.clone();
    let _lease_guard = match params
        .registry
        .acquire_capability_leases(capability.as_ref(), &args, &ctx.cancel)
        .await
    {
        Ok(guard) => guard,
        Err(KernelError::Cancelled) => return cancelled_exec_outcome(),
        Err(err) => return failed_exec_outcome(params.metrics, err.to_string()),
    };

    let blobs = Arc::clone(&ctx.blobs);
    let heartbeat = ctx.heartbeat.clone();
    let child_cancel = ctx.cancel.child();
    let invoke_ctx = InvokeContext {
        cancel: child_cancel.clone(),
        ..ctx
    };

    let mut join_handle = tokio::spawn(async move { capability.invoke(args, invoke_ctx).await });
    let watched = run_with_idle_timeout(params.idle_timeout, &heartbeat, &mut join_handle).await;

    match watched {
        Ok(Ok(Ok(raw_parts))) => {
            params.metrics.record_capability_outcome(false);
            let bounded = offload_oversized_parts(
                raw_parts,
                blobs.as_ref(),
                params.telemetry.as_ref(),
                params.clock.as_ref(),
                params.max_inline_bytes,
            )
            .await;
            CapabilityExecOutcome {
                parts: bounded,
                is_error: false,
                was_cancelled: false,
                error_message: None,
            }
        }
        Ok(Ok(Err(KernelError::Cancelled))) => cancelled_exec_outcome(),
        Ok(Ok(Err(err))) => failed_exec_outcome(params.metrics, err.to_string()),
        Ok(Err(join_err)) => {
            child_cancel.cancel();
            if join_err.is_panic() {
                params.telemetry.record(TelemetryEntry::Trace {
                    kind: "worker.capability_panicked".to_owned(),
                    payload: json!({ "capability": cap_name }),
                    created_at: params.clock.now_ms(),
                });
                failed_exec_outcome(
                    params.metrics,
                    format!("capability '{cap_name}' panicked during execution"),
                )
            } else {
                cancelled_exec_outcome()
            }
        }
        Err(_idle_timed_out) => {
            child_cancel.cancel();
            join_handle.abort();
            let timeout_ms = u64::try_from(params.idle_timeout.as_millis()).unwrap_or(u64::MAX);
            let err = KernelError::CapabilityTimeout {
                name: cap_name.clone(),
                timeout_ms,
            };
            params.telemetry.record(TelemetryEntry::Trace {
                kind: "worker.capability_timeout".to_owned(),
                payload: json!({
                    "capability": cap_name,
                    "idle_timeout_ms": timeout_ms,
                }),
                created_at: params.clock.now_ms(),
            });
            failed_exec_outcome(params.metrics, err.to_string())
        }
    }
}

fn cancelled_exec_outcome() -> CapabilityExecOutcome {
    CapabilityExecOutcome {
        parts: vec![Part::text("cancelled")],
        is_error: true,
        was_cancelled: true,
        error_message: None,
    }
}

fn failed_exec_outcome(metrics: &RuntimeMetrics, msg: String) -> CapabilityExecOutcome {
    metrics.record_capability_outcome(true);
    CapabilityExecOutcome {
        parts: vec![Part::text(msg.clone())],
        is_error: true,
        was_cancelled: false,
        error_message: Some(msg),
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
    pub(crate) budget: JobBudget,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_bytes: usize,
    pub(crate) capability_specs: &'a [CapabilitySpec],
    pub(crate) resolve_capability:
        &'a (dyn Fn(&CapabilityCall) -> Result<Arc<dyn Capability>> + Send + Sync),
    pub(crate) infer: &'a InferCaller,
    pub(crate) registry: &'a Arc<CapabilityRegistry>,
    pub(crate) events: &'a dyn EventStore,
    pub(crate) blobs: &'a Arc<dyn BlobStore>,
    pub(crate) telemetry: &'a Arc<dyn Telemetry>,
    pub(crate) clock: &'a Arc<dyn Clock>,
    pub(crate) metrics: &'a Arc<RuntimeMetrics>,
    pub(crate) on_delta: &'a (dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    pub(crate) on_event: &'a (dyn Fn(&Event) + Send + Sync),
    pub(crate) on_usage: &'a (dyn Fn(&Usage) + Send + Sync),
}

/// Executes an autonomous multi-step cycle (`infer_step` -> concurrent `execute_capability` ->
/// 1:1 `CapabilityResult` pairing -> `StuckDetector` -> `steer` drain) governed by `JobBudget`.
pub(crate) async fn execute_turn(
    params: TurnParams<'_>,
    ctx: &mut Context,
    mut steer_rx: Option<&mut mpsc::UnboundedReceiver<String>>,
    cancel: &CancelToken,
) -> Result<TurnOutcome> {
    let mut budget_tracker = BudgetTracker::new(params.budget.clone());
    let mut stuck_detector =
        StuckDetector::new(params.stuck_warn_threshold, params.stuck_abort_threshold);

    for step_idx in 0..usize::MAX {
        if cancel.is_cancelled() {
            return Ok(TurnOutcome::Interrupted {
                partial_event: None,
            });
        }
        if let Some(reason) = budget_tracker.check_before_step(step_idx) {
            return Err(budget_exceeded(&params, reason)?);
        }

        let outcome = match run_bounded_infer(&params, ctx, &budget_tracker, cancel).await {
            Ok(out) => out,
            Err(KernelError::Cancelled) => {
                return Ok(TurnOutcome::Interrupted {
                    partial_event: None,
                });
            }
            Err(err) => return Err(err),
        };

        (params.on_usage)(&outcome.usage);
        let usage_breach = budget_tracker.record_and_check_usage(&outcome.usage);

        if outcome.is_cancelled() || cancel.is_cancelled() {
            return commit_interrupted_prefix(&params, ctx, outcome.turn).await;
        }

        let calls = outcome.turn.calls.clone();
        let assistant_ev =
            commit_turn_event(&params, ctx, EventKind::Assistant(outcome.turn), false).await?;

        if calls.is_empty() {
            return Ok(TurnOutcome::Completed {
                final_event: assistant_ev,
            });
        }

        if let Some(reason) = usage_breach {
            // Pair every committed `call_id` before aborting so history never contains orphan tool_use blocks.
            commit_skipped_calls(&params, ctx, &calls, "skipped: job budget exceeded", false)
                .await?;
            return Err(budget_exceeded(&params, reason)?);
        }

        let (cancelled_ev, all_errored) = execute_step_calls(&params, ctx, &calls, cancel).await?;
        if let Some(ev) = cancelled_ev {
            return Ok(TurnOutcome::Interrupted {
                partial_event: Some(ev),
            });
        }

        match stuck_detector.observe(&calls, all_errored) {
            StuckVerdict::Healthy => {}
            StuckVerdict::Warn(warning) => {
                let warn_kind = EventKind::User {
                    parts: vec![Part::text(warning)],
                };
                commit_turn_event(&params, ctx, warn_kind, false).await?;
            }
            StuckVerdict::Abort(reason) => {
                params.telemetry.record(TelemetryEntry::Trace {
                    kind: "worker.stuck_loop_aborted".to_owned(),
                    payload: json!({ "caller": params.caller, "reason": reason }),
                    created_at: params.clock.now_ms(),
                });
                return Err(budget_exceeded(&params, reason)?);
            }
        }

        if let Some(rx) = steer_rx.as_deref_mut() {
            drain_steer_messages(&params, ctx, rx).await?;
        }
    }

    Err(budget_exceeded(
        &params,
        "step counter exhausted".to_owned(),
    )?)
}

async fn run_bounded_infer(
    params: &TurnParams<'_>,
    ctx: &Context,
    budget_tracker: &BudgetTracker,
    cancel: &CancelToken,
) -> Result<InferOutcome> {
    let req = InferRequest {
        model: params.model,
        context: ctx,
        capabilities: params.capability_specs,
        temperature: None,
        max_tokens: None,
        reasoning_effort: None,
        extra: None,
    };
    let infer_fut = params
        .infer
        .infer_step(params.caller, req, cancel, params.on_delta);

    if let Some(remaining) = budget_tracker.remaining_duration() {
        if let Ok(res) = tokio::time::timeout(remaining, infer_fut).await {
            res
        } else {
            cancel.cancel();
            let max_ms = params.budget.max_duration_ms.unwrap_or(0);
            Err(budget_exceeded(
                params,
                format!("exceeded max_duration_ms ({max_ms}ms)"),
            )?)
        }
    } else {
        infer_fut.await
    }
}

async fn commit_interrupted_prefix(
    params: &TurnParams<'_>,
    ctx: &mut Context,
    turn: AssistantTurn,
) -> Result<TurnOutcome> {
    if turn.parts.is_empty() && turn.reasoning.is_empty() {
        return Ok(TurnOutcome::Interrupted {
            partial_event: None,
        });
    }
    let partial_kind = EventKind::Assistant(AssistantTurn {
        parts: turn.parts,
        reasoning: turn.reasoning,
        calls: Vec::new(),
    });
    let partial_ev = commit_turn_event(params, ctx, partial_kind, true).await?;
    Ok(TurnOutcome::Interrupted {
        partial_event: Some(partial_ev),
    })
}

fn budget_exceeded(params: &TurnParams<'_>, reason: String) -> Result<KernelError> {
    let job_id = match &params.job_id {
        Some(id) => id.clone(),
        None => JobId::new("foreground")?,
    };
    Ok(KernelError::BudgetExceeded { job_id, reason })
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

async fn commit_skipped_calls(
    params: &TurnParams<'_>,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    message: &str,
    interrupted: bool,
) -> Result<Option<Event>> {
    let mut last_ev = None;
    for call in calls {
        let kind = EventKind::CapabilityResult {
            call_id: call.call_id.clone(),
            parts: vec![Part::text(message)],
            is_error: true,
        };
        last_ev = Some(commit_turn_event(params, ctx, kind, interrupted).await?);
    }
    Ok(last_ev)
}

/// Executes all `calls` concurrently while guaranteeing every committed `call_id` receives an
/// `EventKind::CapabilityResult` in deterministic `0..calls.len()` order (zero orphan `tool_use` blocks).
// Source: Anthropic Messages Tool-Use Pairing Invariant — https://docs.anthropic.com/en/docs/build-with-claude/tool-use
// Derived: every persisted `tool_use` (`CapabilityCall`) must be followed by a matching `tool_result`
// (`CapabilityResult`), even when cancelled or errored mid-batch, to prevent permanent HTTP 400 rejection.
async fn execute_step_calls(
    params: &TurnParams<'_>,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    cancel: &CancelToken,
) -> Result<(Option<Event>, bool)> {
    if cancel.is_cancelled() {
        let last = commit_skipped_calls(params, ctx, calls, "cancelled", true).await?;
        return Ok((last, true));
    }

    let mut outcomes: Vec<Option<CapabilityExecOutcome>> = vec![None; calls.len()];
    let mut set = JoinSet::new();

    for (idx, call) in calls.iter().enumerate() {
        match (params.resolve_capability)(call) {
            Ok(cap) => {
                let reg = Arc::clone(params.registry);
                let tel = Arc::clone(params.telemetry);
                let clk = Arc::clone(params.clock);
                let met = Arc::clone(params.metrics);
                let idle_timeout = params.capability_idle_timeout;
                let max_inline_bytes = params.max_inline_bytes;
                let args = call.args.clone();
                let invoke_ctx = InvokeContext::new(
                    params.job_id.clone(),
                    params.source.clone(),
                    Arc::clone(params.blobs),
                    cancel.child(),
                );
                set.spawn(async move {
                    let out = execute_capability(
                        ExecuteCapabilityParams {
                            registry: &reg,
                            telemetry: &tel,
                            clock: &clk,
                            metrics: &met,
                            idle_timeout,
                            max_inline_bytes,
                        },
                        cap,
                        args,
                        invoke_ctx,
                    )
                    .await;
                    (idx, out)
                });
            }
            Err(err) => {
                outcomes[idx] = Some(failed_exec_outcome(params.metrics, err.to_string()));
            }
        }
    }

    while let Some(joined) = set.join_next().await {
        match joined {
            Ok((idx, out)) => outcomes[idx] = Some(out),
            Err(join_err) => {
                let fallback = if join_err.is_panic() {
                    failed_exec_outcome(
                        params.metrics,
                        "capability task panicked unexpectedly".to_owned(),
                    )
                } else {
                    cancelled_exec_outcome()
                };
                if let Some(slot) = outcomes.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(fallback);
                }
            }
        }
    }

    let turn_cancelled = cancel.is_cancelled();
    let mut all_errored = true;
    let mut last_ev = None;

    for (idx, call) in calls.iter().enumerate() {
        let exec = outcomes[idx].take().unwrap_or_else(cancelled_exec_outcome);
        if !exec.is_error {
            all_errored = false;
        }
        let was_cancelled = exec.was_cancelled && turn_cancelled;
        let result_kind = EventKind::CapabilityResult {
            call_id: call.call_id.clone(),
            parts: exec.parts,
            is_error: exec.is_error,
        };
        last_ev = Some(commit_turn_event(params, ctx, result_kind, was_cancelled).await?);
    }

    if turn_cancelled {
        Ok((last_ev, all_errored))
    } else {
        Ok((None, all_errored))
    }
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
