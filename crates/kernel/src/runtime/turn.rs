// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unified `run_turn` execution loop shared 100% identically by Foreground and every `Bot`.
//!
//! Coordinates `PriorityInbox` step-level `Urgent` preemption (`PreemptStep`), non-preemptive
//! `High > Normal > Low` step-boundary message draining, whole-turn `AbortTurn`, delegated
//! [`super::recovery::infer_with_recovery`] healing, `StuckDetector` doom-loop guardrails, and
//! `final_response && inbox.is_empty()` exit.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use proto::ReasoningEffort;
use proto::capability::{CapabilityCall, CapabilitySpec};
use proto::event::{AssistantTurn, Event, EventKind, Part, Source};
use proto::policy::BotPolicy;
use serde_json::json;

use crate::cancel::CancelToken;
use crate::capability::{
    BatchDeps, BudgetTracker, Caller, CapabilityRegistry, ObservedCall, RunBudget, StuckDetector,
    StuckVerdict, execute_batch,
};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::hook::HookRegistry;
use crate::oracle::{Context, InferCaller, InferDelta};
use crate::runtime::inbox::{Envelope, PriorityInbox};
use crate::runtime::recovery::infer_with_recovery;
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};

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

    /// Persists or updates ground-truth `Usage` immediately after every completed or cancelled
    /// `Oracle::infer` attempt (never skipped on preemption, abort, late arrivals, or budget breach).
    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()>;

    /// Optional proactive step-boundary compaction check (e.g. `Bot` checks 75% watermark after
    /// healthy steps; Foreground compacts asynchronously after turn completion).
    ///
    /// `ctx` is `Some` when another step in the current Turn will follow (so `ctx.items` must be
    /// re-projected with fresh `BeforeInfer` context), and `None` when the Turn has already
    /// completed and `ctx` is about to be dropped.
    async fn maybe_compact_after_step(
        &mut self,
        _usage: &Usage,
        _ctx: Option<&mut Context>,
    ) -> Result<()> {
        Ok(())
    }

    /// Stage-1 emergency recovery when `Oracle::infer` hits `ContextOverflow` before first delta:
    /// runs real same-model compaction (ignoring the 75% watermark) and rebuilds `ctx.items` in-place.
    ///
    /// Returns `Ok(true)` if compaction succeeded and shrank `ctx.items`, or `Ok(false)` to fall
    /// back to deterministic in-memory [`trim_context_for_overflow`].
    async fn emergency_compact(
        &mut self,
        _ctx: &mut Context,
        _cancel: &CancelToken,
    ) -> Result<bool> {
        Ok(false)
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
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
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
    pub(crate) capability_specs: &'a [CapabilitySpec],
    pub(crate) bot_policy: Option<&'a BotPolicy>,
    pub(crate) bot_labels: Option<&'a Arc<BTreeMap<String, String>>>,
    pub(crate) budget: RunBudget,
    pub(crate) capability_idle_timeout: Duration,
    pub(crate) stuck_warn_threshold: usize,
    pub(crate) stuck_abort_threshold: usize,
    pub(crate) max_inline_bytes: usize,
    pub(crate) infer: &'a InferCaller,
    pub(crate) registry: &'a Arc<CapabilityRegistry>,
    pub(crate) hooks: &'a Arc<HookRegistry>,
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
        if step_cancel.is_cancelled() {
            drop(step_guard);
            if let Some(aborted) = abort_or_drain(host, ctx, inbox, turn_abort).await? {
                return Ok(aborted);
            }
            continue;
        }

        let outcome =
            match infer_with_recovery(deps, host, ctx, &budget_tracker, &step_cancel).await {
                Ok(out) => out,
                Err(KernelError::Cancelled) => {
                    drop(step_guard);
                    if let Some(aborted) = abort_or_drain(host, ctx, inbox, turn_abort).await? {
                        return Ok(aborted);
                    }
                    continue;
                }
                Err(err) => return Err(err),
            };

        let usage_breach = budget_tracker.record_and_check_usage(&outcome.usage);
        host.record_step_usage(&outcome.usage).await?;

        if outcome.is_cancelled() || step_cancel.is_cancelled() {
            drop(step_guard);
            let partial = commit_interrupted_turn(host, ctx, outcome.turn).await?;
            if turn_abort.is_cancelled() {
                return Ok(TurnOutcome::Aborted {
                    partial_event: partial,
                });
            }
            drain_and_commit_envelopes(host, ctx, inbox).await?;
            continue;
        }

        let calls = outcome.turn.calls.clone();
        let assistant_event =
            commit_and_append_item(host, ctx, EventKind::Assistant(outcome.turn), false).await?;

        if calls.is_empty() {
            drop(step_guard);
            if let Some(done) = finish_no_call_step(
                host,
                ctx,
                inbox,
                &outcome.usage,
                usage_breach,
                assistant_event,
            )
            .await?
            {
                return Ok(done);
            }
            continue;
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

        let committed =
            run_and_commit_calls(deps, host, ctx, &calls, &budget_tracker, &step_cancel).await?;
        let step_was_preempted = step_cancel.is_cancelled();
        drop(step_guard);

        if turn_abort.is_cancelled() {
            return Ok(TurnOutcome::Aborted {
                partial_event: committed.into_iter().last(),
            });
        }
        if !step_was_preempted {
            let obs = pair_observations(&calls, &committed);
            check_stuck_detector(deps, host, ctx, &mut stuck_detector, &obs).await?;
        }

        drain_and_commit_envelopes(host, ctx, inbox).await?;
        host.maybe_compact_after_step(&outcome.usage, Some(ctx))
            .await?;
    }
}

async fn abort_or_drain<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
    turn_abort: &CancelToken,
) -> Result<Option<TurnOutcome>> {
    if turn_abort.is_cancelled() {
        return Ok(Some(TurnOutcome::Aborted {
            partial_event: None,
        }));
    }
    drain_and_commit_envelopes(host, ctx, inbox).await?;
    Ok(None)
}

async fn finish_no_call_step<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
    usage: &Usage,
    usage_breach: Option<String>,
    assistant_event: Event,
) -> Result<Option<TurnOutcome>> {
    if drain_and_commit_envelopes(host, ctx, inbox).await? {
        if let Some(reason) = usage_breach {
            return Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason,
            });
        }
        host.maybe_compact_after_step(usage, Some(ctx)).await?;
        return Ok(None);
    }
    host.maybe_compact_after_step(usage, None).await?;
    Ok(Some(TurnOutcome::Completed {
        final_event: assistant_event,
    }))
}

async fn drain_and_commit_envelopes<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
) -> Result<bool> {
    let batch = inbox.drain_ready();
    if batch.is_empty() {
        return Ok(false);
    }
    host.commit_envelopes(ctx, batch).await?;
    Ok(true)
}

async fn run_and_commit_calls<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    budget_tracker: &BudgetTracker,
    step_cancel: &CancelToken,
) -> Result<Vec<Event>> {
    host.on_capability_calls(calls);
    let caller = host.caller();
    let call_cancel = step_cancel.child();
    let budget_expired = Arc::new(AtomicBool::new(false));
    let budget_timer = budget_tracker.remaining_duration().map(|remaining| {
        let cancel_clone = call_cancel.clone();
        let expired_flag = Arc::clone(&budget_expired);
        AbortOnDrop(tokio::spawn(async move {
            tokio::time::sleep(remaining).await;
            expired_flag.store(true, Ordering::Release);
            cancel_clone.cancel();
        }))
    });

    let batch = execute_batch(
        BatchDeps {
            registry: deps.registry,
            hooks: deps.hooks,
            blobs: deps.blobs,
            telemetry: deps.telemetry,
            clock: deps.clock,
            metrics: deps.metrics,
            bot_policy: deps.bot_policy,
            bot_labels: deps.bot_labels,
            idle_timeout: deps.capability_idle_timeout,
            max_inline_bytes: deps.max_inline_bytes,
        },
        calls,
        &caller,
        &call_cancel,
    )
    .await;
    drop(budget_timer);

    let mut committed = Vec::with_capacity(calls.len());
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
        committed.push(event);
    }

    if budget_expired.load(Ordering::Acquire) {
        let max_ms = deps.budget.max_duration_ms.unwrap_or(0);
        return Err(KernelError::GuardrailExceeded {
            actor: host.actor_id().to_owned(),
            reason: format!("exceeded max_duration_ms ({max_ms}ms)"),
        });
    }

    Ok(committed)
}

fn pair_observations<'a>(
    calls: &'a [CapabilityCall],
    committed_results: &'a [Event],
) -> Vec<ObservedCall<'a>> {
    calls
        .iter()
        .zip(committed_results.iter())
        .filter_map(|(call, event)| match &event.kind {
            EventKind::CapabilityResult {
                parts, is_error, ..
            } => Some(ObservedCall {
                call,
                result_parts: parts,
                is_error: *is_error,
            }),
            _ => None,
        })
        .collect()
}

async fn check_stuck_detector<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    detector: &mut StuckDetector,
    observations: &[ObservedCall<'_>],
) -> Result<()> {
    match detector.observe(observations) {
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

/// Rejects empty `parts` slices or slices containing only blank whitespace text parts.
pub(crate) fn validate_non_empty_parts(parts: &[Part]) -> Result<()> {
    let has_content = parts.iter().any(|part| match part {
        Part::Text { text } => !text.trim().is_empty(),
        Part::Blob { .. } | Part::Data { .. } => true,
    });
    if has_content {
        Ok(())
    } else {
        Err(KernelError::InvalidArgument(
            "'parts' must contain at least one non-empty text, blob, or data part".to_owned(),
        ))
    }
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

/// Builds a `[source: <id> (<kind>)]` attribution header for a direct external [`Source`]
/// (e.g. Control/Extension `bot.talk` without a persisted channel message ID).
pub(crate) fn format_source_header(source: &Source) -> String {
    match source
        .meta
        .get("label")
        .and_then(proto::Value::as_str)
        .map(str::trim)
    {
        Some(label) if !label.is_empty() => {
            format!("[source: {} ({}, \"{label}\")]", source.id, source.kind)
        }
        _ => format!("[source: {} ({})]", source.id, source.kind),
    }
}

/// Builds a `[source: <id> (<kind>) #<event_id>]` (plus optional `reply_to=#<ref_id>`)
/// attribution header for an external channel message delivered to Foreground.
pub(crate) fn format_channel_source_header(
    source: &Source,
    event_id: u64,
    reply_to: Option<u64>,
) -> String {
    let reply_suffix = reply_to.map_or_else(String::new, |id| format!(" reply_to=#{id}"));
    match source
        .meta
        .get("label")
        .and_then(proto::Value::as_str)
        .map(str::trim)
    {
        Some(label) if !label.is_empty() => format!(
            "[source: {} ({}, \"{label}\") #{event_id}{reply_suffix}]",
            source.id, source.kind
        ),
        _ => format!(
            "[source: {} ({}) #{event_id}{reply_suffix}]",
            source.id, source.kind
        ),
    }
}

/// Builds an unforgeable `[source: <id> (<kind>, recorded)]` attribution header for passive
/// external facts appended directly onto `Timeline::Foreground` via `"event.append"`.
pub(crate) fn format_recorded_source_header(source: &Source) -> String {
    match source
        .meta
        .get("label")
        .and_then(proto::Value::as_str)
        .map(str::trim)
    {
        Some(label) if !label.is_empty() => {
            format!(
                "[source: {} ({}, \"{label}\", recorded)]",
                source.id, source.kind
            )
        }
        _ => format!("[source: {} ({}, recorded)]", source.id, source.kind),
    }
}
