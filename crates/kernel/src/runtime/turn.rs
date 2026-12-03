// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `run_turn` execution loop shared 100% identically by Foreground and every `Bot`.
//!
//! Coordinates `PriorityInbox` step-level `Urgent` preemption (`PreemptStep`), non-preemptive
//! `High > Normal > Low` step-boundary message draining, whole-turn `AbortTurn`, `ContextOverflow`
//! self-healing, `StuckDetector` doom-loop guardrails, and `final_response && inbox.is_empty()` exit.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::{
    BatchDeps, BudgetTracker, Caller, CapabilityRegistry, RunBudget, StuckDetector, StuckVerdict,
    execute_batch,
};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::oracle::{Context, InferCaller, InferDelta, InferOutcome, InferRequest};
use crate::runtime::align::trim_context_for_overflow;
use crate::runtime::inbox::{Envelope, PriorityInbox};
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};

const MAX_OVERFLOW_RETRIES: usize = 2;

/// Thin adapter trait isolating peripheral policy hooks between Foreground and `Bot`
/// without polluting the unified [`run_turn`] state machine.
#[async_trait]
pub(crate) trait TurnHost: Send + Sync {
    /// Diagnostic actor identifier (`"foreground"` or `"bot:<id>"`).
    fn actor_id(&self) -> &str;

    /// Unforgeable [`Caller`] identity passed to capabilities invoked in the current step.
    fn caller(&self) -> Caller;

    /// Receives borrowed incremental `Text` / `Reasoning` slices during `Oracle::infer`.
    fn on_delta(&self, delta: InferDelta<'_>);

    /// Optional live-telemetry hook fired right before executing a step's capability batch.
    fn on_capability_calls(&self, _calls: &[CapabilityCall]) {}

    /// Optional live-telemetry hook fired as each capability call result commits.
    fn on_capability_result(&self, _call_id: &str, _name: &str, _parts: &[Part], _is_error: bool) {}

    /// Persists an `Assistant` or `CapabilityResult` event onto this agent's authoritative `Timeline`.
    async fn commit_step_event(&mut self, kind: EventKind, interrupted: bool) -> Result<Event>;

    /// Commits newly drained `PriorityInbox` [`Envelope`]s as `EventKind::User` onto this agent's
    /// `Timeline` and `ctx.items` (updating `anchor` / `hop` / channel ingestion cursor as needed).
    async fn commit_envelopes(&mut self, ctx: &mut Context, envelopes: Vec<Envelope>)
    -> Result<()>;

    /// Invoked after each completed step with the step's ground-truth `Usage` (e.g. `Bot` checks
    /// watermark for synchronous compaction; Foreground updates live context metrics).
    async fn after_step(&mut self, usage: &Usage, ctx: &mut Context) -> Result<()>;
}

/// Converged terminal state of [`run_turn`].
#[derive(Debug, Clone)]
pub(crate) enum TurnOutcome {
    /// Model emitted `final_response` (`calls.is_empty()`) and `PriorityInbox` was verified empty.
    Completed { final_event: Event },
    /// Turn was terminated cooperatively via `turn_abort` (`Cancel`, `stop`, `close`, or `shutdown`).
    Aborted { partial_event: Option<Event> },
}

/// Shared execution dependencies for [`run_turn`].
pub(crate) struct TurnDeps<'a> {
    pub(crate) model: &'a str,
    pub(crate) capability_specs: &'a [CapabilitySpec],
    pub(crate) budget: RunBudget,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_bytes: usize,
    pub(crate) infer: &'a InferCaller,
    pub(crate) registry: &'a Arc<CapabilityRegistry>,
    pub(crate) blobs: &'a Arc<dyn BlobStore>,
    pub(crate) telemetry: &'a Arc<dyn Telemetry>,
    pub(crate) clock: &'a Arc<dyn Clock>,
    pub(crate) metrics: &'a Arc<RuntimeMetrics>,
}

/// Runs the unified Agent Turn Loop until `final_response` coincides with an empty `inbox`
/// or `turn_abort` triggers.
pub(crate) async fn run_turn<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    inbox: &PriorityInbox,
    ctx: &mut Context,
    turn_abort: &CancelToken,
) -> Result<TurnOutcome> {
    let mut budget_tracker = BudgetTracker::new(deps.budget.clone());
    let mut stuck_detector =
        StuckDetector::new(deps.stuck_warn_threshold, deps.stuck_abort_threshold);

    loop {
        if turn_abort.is_cancelled() {
            return Ok(TurnOutcome::Aborted {
                partial_event: None,
            });
        }
        if let Some(reason) = budget_tracker.check_before_step() {
            return Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason,
            });
        }

        let (step_cancel, step_guard) = inbox.begin_step(turn_abort);
        let outcome =
            match infer_with_overflow_healing(deps, host, ctx, &budget_tracker, &step_cancel).await
            {
                Ok(out) => out,
                Err(KernelError::Cancelled) => {
                    drop(step_guard);
                    if turn_abort.is_cancelled() {
                        return Ok(TurnOutcome::Aborted {
                            partial_event: None,
                        });
                    }
                    let urgent_batch = inbox.drain_ready();
                    host.commit_envelopes(ctx, urgent_batch).await?;
                    continue;
                }
                Err(err) => return Err(err),
            };

        let usage_breach = budget_tracker.record_and_check_usage(&outcome.usage);

        if outcome.is_cancelled() || step_cancel.is_cancelled() {
            drop(step_guard);
            let partial = commit_interrupted_turn(host, ctx, outcome.turn).await?;
            if turn_abort.is_cancelled() {
                return Ok(TurnOutcome::Aborted {
                    partial_event: partial,
                });
            }
            let urgent_batch = inbox.drain_ready();
            host.commit_envelopes(ctx, urgent_batch).await?;
            continue;
        }

        let calls = outcome.turn.calls.clone();
        let assistant_event =
            commit_and_append_item(host, ctx, EventKind::Assistant(outcome.turn), false).await?;

        if calls.is_empty() {
            drop(step_guard);
            let late_arrivals = inbox.drain_ready();
            if !late_arrivals.is_empty() {
                host.commit_envelopes(ctx, late_arrivals).await?;
                continue;
            }
            host.after_step(&outcome.usage, ctx).await?;
            return Ok(TurnOutcome::Completed {
                final_event: assistant_event,
            });
        }

        if let Some(reason) = usage_breach {
            drop(step_guard);
            commit_skipped_results(host, ctx, &calls, "skipped: run budget exceeded", false)
                .await?;
            return Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason,
            });
        }

        let (last_result_event, all_errored) =
            run_and_commit_calls(deps, host, ctx, &calls, &step_cancel).await?;
        let step_was_preempted = step_cancel.is_cancelled();
        drop(step_guard);

        if turn_abort.is_cancelled() {
            return Ok(TurnOutcome::Aborted {
                partial_event: last_result_event,
            });
        }

        if !step_was_preempted {
            check_stuck_detector(deps, host, ctx, &mut stuck_detector, &calls, all_errored).await?;
        }

        let queued = inbox.drain_ready();
        if !queued.is_empty() {
            host.commit_envelopes(ctx, queued).await?;
        }
        host.after_step(&outcome.usage, ctx).await?;
    }
}

async fn infer_with_overflow_healing<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &H,
    ctx: &mut Context,
    budget_tracker: &BudgetTracker,
    step_cancel: &CancelToken,
) -> Result<InferOutcome> {
    let mut attempt = 0_usize;
    loop {
        let emitted_delta = AtomicBool::new(false);
        let on_delta = |delta: InferDelta<'_>| {
            emitted_delta.store(true, Ordering::Relaxed);
            host.on_delta(delta);
        };
        let req = InferRequest {
            model: deps.model,
            context: ctx,
            capabilities: deps.capability_specs,
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
            extra: None,
        };

        let fut = deps
            .infer
            .infer_step(host.actor_id(), req, step_cancel, &on_delta);
        let res = if let Some(remaining) = budget_tracker.remaining_duration() {
            if let Ok(inner) = tokio::time::timeout(remaining, fut).await {
                inner
            } else {
                step_cancel.cancel();
                let max_ms = deps.budget.max_duration_ms.unwrap_or(0);
                Err(KernelError::GuardrailExceeded {
                    actor: host.actor_id().to_owned(),
                    reason: format!("exceeded max_duration_ms ({max_ms}ms)"),
                })
            }
        } else {
            fut.await
        };

        match res {
            Err(err)
                if err.is_context_overflow()
                    && !emitted_delta.load(Ordering::Relaxed)
                    && attempt < MAX_OVERFLOW_RETRIES
                    && trim_context_for_overflow(ctx) =>
            {
                attempt += 1;
                deps.telemetry.record(TelemetryEntry::Trace {
                    kind: "runtime.context_overflow_retry".to_owned(),
                    payload: json!({
                        "actor": host.actor_id(),
                        "attempt": attempt,
                        "remaining_items": ctx.items.len(),
                    }),
                    created_at: deps.clock.now_ms(),
                });
            }
            other => return other,
        }
    }
}

async fn run_and_commit_calls<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    step_cancel: &CancelToken,
) -> Result<(Option<Event>, bool)> {
    host.on_capability_calls(calls);
    let caller = host.caller();
    let batch = execute_batch(
        BatchDeps {
            registry: deps.registry,
            blobs: deps.blobs,
            telemetry: deps.telemetry,
            clock: deps.clock,
            metrics: deps.metrics,
            idle_timeout: deps.capability_idle_timeout,
            max_inline_bytes: deps.max_inline_bytes,
        },
        calls,
        &caller,
        step_cancel,
    )
    .await;

    let mut last_event = None;
    for (call, (result_kind, interrupted)) in calls.iter().zip(batch.results) {
        let event = commit_and_append_item(host, ctx, result_kind, interrupted).await?;
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = &event.kind
        {
            host.on_capability_result(call_id, &call.name, parts, *is_error);
        }
        last_event = Some(event);
    }
    Ok((last_event, batch.all_errored))
}

async fn check_stuck_detector<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    detector: &mut StuckDetector,
    calls: &[CapabilityCall],
    all_errored: bool,
) -> Result<()> {
    match detector.observe(calls, all_errored) {
        StuckVerdict::Healthy => Ok(()),
        StuckVerdict::Warn(warning) => {
            let warn_kind = EventKind::User {
                parts: vec![Part::text(warning)],
            };
            commit_and_append_item(host, ctx, warn_kind, false).await?;
            Ok(())
        }
        StuckVerdict::Abort(reason) => {
            deps.telemetry.record(TelemetryEntry::Trace {
                kind: "runtime.stuck_loop_aborted".to_owned(),
                payload: json!({ "actor": host.actor_id(), "reason": reason }),
                created_at: deps.clock.now_ms(),
            });
            Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason,
            })
        }
    }
}

async fn commit_interrupted_turn<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    turn: AssistantTurn,
) -> Result<Option<Event>> {
    if turn.parts.is_empty() && turn.reasoning.is_empty() {
        return Ok(None);
    }
    let partial_kind = EventKind::Assistant(AssistantTurn {
        parts: turn.parts,
        reasoning: turn.reasoning,
        calls: Vec::new(),
    });
    let event = commit_and_append_item(host, ctx, partial_kind, true).await?;
    Ok(Some(event))
}

async fn commit_skipped_results<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    message: &str,
    interrupted: bool,
) -> Result<()> {
    for call in calls {
        let kind = EventKind::CapabilityResult {
            call_id: call.call_id.clone(),
            parts: vec![Part::text(message)],
            is_error: true,
        };
        commit_and_append_item(host, ctx, kind, interrupted).await?;
    }
    Ok(())
}

async fn commit_and_append_item<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    kind: EventKind,
    interrupted: bool,
) -> Result<Event> {
    let event = host.commit_step_event(kind.clone(), interrupted).await?;
    ctx.items.push(kind);
    Ok(event)
}

/// Prepends an attribution header (`[from: ...]` or `[source: ...]`) on its own line so
/// multiline Markdown blocks in `parts` retain valid line-leading syntax.
pub(crate) fn prepend_attribution(header: &str, mut parts: Vec<Part>) -> Vec<Part> {
    if let Some(Part::Text { text }) = parts.first_mut() {
        *text = format!("{header}\n{text}");
        parts
    } else {
        let mut out = Vec::with_capacity(parts.len() + 1);
        out.push(Part::text(header));
        out.extend(parts);
        out
    }
}

/// Builds a `[source: <id> (<kind>)]` attribution header for an external [`Source`].
pub(crate) fn format_source_header(source: &Source) -> String {
    format!("[source: {} ({})]", source.id, source.kind)
}
