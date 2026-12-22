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
    BatchDeps, BatchOutcome, BudgetTracker, CallSignals, Caller, CapabilityRegistry, ExecutionMode,
    ObservedCall, ResourceAccess, RunBudget, StagedAction, StuckDetector, StuckVerdict,
    execute_batch,
};
use crate::clock::Clock;
use crate::error::{KernelError, Result};
use crate::hook::HookRegistry;
use crate::oracle::{Context, InferCaller, InferDelta};
use crate::runtime::inbox::{Envelope, PriorityInbox, StepSignals};
use crate::runtime::recovery::infer_with_recovery;
use crate::store::BlobStore;
use crate::telemetry::{RuntimeMetrics, Telemetry, TelemetryEntry, Usage};

/// Host decision when an [`ExecutionMode::Speculative`] batch encounters an `Immediate` capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BarrierDecision {
    /// Execution lease acquired (and any staged actions flushed); re-run this batch directly.
    ExecuteDirect,
    /// Committed history advanced or conflicted while waiting for the lease; rebase cleanly.
    Rebase,
    /// Batch was preempted or a prerequisite staged flush failed before direct execution;
    /// record paired error results and optionally append a factual recovery note before continuing.
    CancelBatch {
        reason: String,
        follow_up_note: Option<String>,
    },
}

/// Thin adapter trait isolating peripheral policy hooks between Foreground and `Bot`
/// without polluting the unified [`run_turn`] state machine.
#[async_trait]
pub(crate) trait TurnHost: Send + Sync {
    /// Diagnostic actor identifier (`"foreground"` or `"bot:<id>"`).
    fn actor_id(&self) -> &str;

    /// Unforgeable [`Caller`] identity passed to capabilities invoked in the current step.
    fn caller(&self) -> Caller;

    /// Execution discipline for capability batches (`Direct` for Bots and leased Foreground turns,
    /// `Speculative` for unleased Foreground trajectories).
    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Direct
    }

    /// Receives borrowed incremental `Text` / `Reasoning` slices during `Oracle::infer`.
    fn on_delta(&self, delta: InferDelta<'_>);

    /// Optional live-telemetry hook fired right before executing a step's capability batch.
    fn on_capability_calls(&self, _calls: &[CapabilityCall]) {}

    /// Optional live-telemetry hook fired as each capability call result completes or stages.
    fn on_capability_result(
        &self,
        _call_id: &str,
        _name: &str,
        _parts: &[Part],
        _is_error: bool,
        _staged: bool,
    ) {
    }

    /// Records a single call's resolved scoped resource footprint (`R^res`, `W^res`) and optional
    /// speculatively buffered [`StagedAction`].
    fn record_call_effect(
        &mut self,
        _access: &ResourceAccess,
        _staged_action: Option<StagedAction>,
    ) {
    }

    /// Optional pre-step gate executed after registering `step_cancel` and before invoking
    /// `Oracle::infer` (used by unleased Foreground trajectories to wait until lease `L` is free).
    async fn before_step(&mut self, _cancel: &CancelToken) -> Result<()> {
        Ok(())
    }

    /// Invoked when an [`ExecutionMode::Speculative`] batch hits at least one `Immediate` capability.
    async fn on_immediate_barrier(
        &mut self,
        _immediate_names: &[String],
        _cancel: &CancelToken,
    ) -> Result<BarrierDecision> {
        Ok(BarrierDecision::ExecuteDirect)
    }

    /// Records an `Assistant`, `CapabilityResult`, or guardrail `User` step event (persisting
    /// directly onto `Timeline::Bot` for Bots, or buffering in memory for Foreground trajectories).
    async fn record_step_event(
        &mut self,
        kind: EventKind,
        interrupted: bool,
    ) -> Result<Option<Event>>;

    /// Records newly drained `PriorityInbox` [`Envelope`]s as `EventKind::User` onto this agent's
    /// tape or in-memory trajectory and appends them to `ctx.items`.
    async fn record_envelopes(&mut self, ctx: &mut Context, envelopes: Vec<Envelope>)
    -> Result<()>;

    /// Persists or updates ground-truth `Usage` immediately after every completed or cancelled
    /// `Oracle::infer` attempt (never skipped on preemption, abort, late arrivals, or budget breach).
    async fn record_step_usage(&mut self, usage: &Usage) -> Result<()>;

    /// Optional proactive mid-turn step-boundary compaction check (e.g. `Bot` checks the soft
    /// context watermark after a tool step before the next inference step so `ctx.items` can be
    /// re-projected in place; turn-end compaction runs asynchronously after turn finalization).
    async fn maybe_compact_after_step(&mut self, _usage: &Usage, _ctx: &mut Context) -> Result<()> {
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
    Completed { final_event: Option<Event> },
    /// Turn was terminated cooperatively via `turn_abort` (`Cancel`, `stop`, `close`, or `shutdown`).
    Aborted { partial_event: Option<Event> },
    /// Speculative trajectory must rebase onto a newer committed Foreground snapshot.
    NeedsRebase,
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

        let (step_signals, step_guard) = inbox.begin_step(turn_abort);
        if !await_step_gate(host, &step_signals.cancel).await? {
            drop(step_guard);
            if let Some(aborted) = abort_or_drain(host, ctx, inbox, turn_abort).await? {
                return Ok(aborted);
            }
            continue;
        }

        let outcome =
            match infer_with_recovery(deps, host, ctx, &budget_tracker, &step_signals.cancel).await
            {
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

        if outcome.is_cancelled() || step_signals.cancel.is_cancelled() {
            drop(step_guard);
            if let Some(aborted) =
                finish_interrupted_step(host, ctx, inbox, outcome.turn, turn_abort).await?
            {
                return Ok(aborted);
            }
            continue;
        }

        let calls = outcome.turn.calls.clone();
        let assistant_event =
            record_and_append_item(host, ctx, EventKind::Assistant(outcome.turn), false).await?;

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
            return reject_calls_on_budget_breach(host, ctx, &calls, reason).await;
        }

        let batch_outcome =
            run_and_record_calls(deps, host, ctx, &calls, &budget_tracker, &step_signals).await?;
        let step_disrupted =
            step_signals.cancel.is_cancelled() || step_signals.detach.is_cancelled();
        drop(step_guard);

        let (result_kinds, last_event) = match batch_outcome {
            CallBatchResult::NeedsRebase => return Ok(TurnOutcome::NeedsRebase),
            CallBatchResult::CancelledBatch => {
                if let Some(aborted) = abort_or_drain(host, ctx, inbox, turn_abort).await? {
                    return Ok(aborted);
                }
                continue;
            }
            CallBatchResult::Completed { kinds, last_event } => (kinds, last_event.map(|ev| *ev)),
        };

        if turn_abort.is_cancelled() {
            return Ok(TurnOutcome::Aborted {
                partial_event: last_event,
            });
        }
        if !step_disrupted {
            let obs = pair_observations(&calls, &result_kinds);
            check_stuck_detector(deps, host, ctx, &mut stuck_detector, &obs).await?;
        }

        drain_and_record_envelopes(host, ctx, inbox).await?;
        host.maybe_compact_after_step(&outcome.usage, ctx).await?;
    }
}

async fn await_step_gate<H: TurnHost>(host: &mut H, step_cancel: &CancelToken) -> Result<bool> {
    if step_cancel.is_cancelled() {
        return Ok(false);
    }
    match host.before_step(step_cancel).await {
        Ok(()) => Ok(true),
        Err(KernelError::Cancelled) => Ok(false),
        Err(err) => Err(err),
    }
}

async fn reject_calls_on_budget_breach<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    reason: String,
) -> Result<TurnOutcome> {
    record_skipped_results(host, ctx, calls, "skipped: run budget exceeded", false).await?;
    Err(KernelError::GuardrailExceeded {
        actor: host.actor_id().to_owned(),
        reason,
    })
}

async fn finish_interrupted_step<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
    turn: AssistantTurn,
    turn_abort: &CancelToken,
) -> Result<Option<TurnOutcome>> {
    let partial = record_interrupted_turn(host, ctx, turn).await?;
    if turn_abort.is_cancelled() {
        return Ok(Some(TurnOutcome::Aborted {
            partial_event: partial,
        }));
    }
    drain_and_record_envelopes(host, ctx, inbox).await?;
    Ok(None)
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
    drain_and_record_envelopes(host, ctx, inbox).await?;
    Ok(None)
}

async fn finish_no_call_step<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
    usage: &Usage,
    usage_breach: Option<String>,
    assistant_event: Option<Event>,
) -> Result<Option<TurnOutcome>> {
    if drain_and_record_envelopes(host, ctx, inbox).await? {
        if let Some(reason) = usage_breach {
            return Err(KernelError::GuardrailExceeded {
                actor: host.actor_id().to_owned(),
                reason,
            });
        }
        host.maybe_compact_after_step(usage, ctx).await?;
        return Ok(None);
    }
    Ok(Some(TurnOutcome::Completed {
        final_event: assistant_event,
    }))
}

async fn drain_and_record_envelopes<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    inbox: &PriorityInbox,
) -> Result<bool> {
    let batch = inbox.drain_ready();
    if batch.is_empty() {
        return Ok(false);
    }
    host.record_envelopes(ctx, batch).await?;
    Ok(true)
}

enum CallBatchResult {
    Completed {
        kinds: Vec<EventKind>,
        last_event: Option<Box<Event>>,
    },
    CancelledBatch,
    NeedsRebase,
}

async fn run_and_record_calls<H: TurnHost>(
    deps: &TurnDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    budget_tracker: &BudgetTracker,
    step_signals: &StepSignals,
) -> Result<CallBatchResult> {
    host.on_capability_calls(calls);
    let caller = host.caller();
    let call_signals = CallSignals {
        hard_cancel: step_signals.hard_cancel.child(),
        step_cancel: step_signals.cancel.child(),
        step_detach: step_signals.detach.clone(),
    };
    let budget_expired = Arc::new(AtomicBool::new(false));
    let budget_timer = budget_tracker.remaining_duration().map(|remaining| {
        let hard_clone = call_signals.hard_cancel.clone();
        let step_clone = call_signals.step_cancel.clone();
        let expired_flag = Arc::clone(&budget_expired);
        AbortOnDrop(tokio::spawn(async move {
            tokio::time::sleep(remaining).await;
            expired_flag.store(true, Ordering::Release);
            hard_clone.cancel();
            step_clone.cancel();
        }))
    });

    let batch_deps = BatchDeps {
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
    };

    let completed =
        match execute_batch_with_barrier(batch_deps, host, ctx, calls, &caller, &call_signals)
            .await?
        {
            BarrierExecution::Completed(items) => items,
            BarrierExecution::ShortCircuit(result) => {
                drop(budget_timer);
                return Ok(result);
            }
        };
    drop(budget_timer);

    let mut kinds = Vec::with_capacity(calls.len());
    let mut last_event = None;
    for (call, item) in calls.iter().zip(completed) {
        host.record_call_effect(&item.access, item.staged_action);
        if let EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } = &item.result
        {
            host.on_capability_result(call_id, &call.name, parts, *is_error, item.staged);
        }
        let event =
            record_and_append_item(host, ctx, item.result.clone(), item.interrupted).await?;
        if let Some(ev) = event {
            last_event = Some(Box::new(ev));
        }
        kinds.push(item.result);
    }

    if budget_expired.load(Ordering::Acquire) {
        let max_ms = deps.budget.max_duration_ms.unwrap_or(0);
        return Err(KernelError::GuardrailExceeded {
            actor: host.actor_id().to_owned(),
            reason: format!("exceeded max_duration_ms ({max_ms}ms)"),
        });
    }

    Ok(CallBatchResult::Completed { kinds, last_event })
}

enum BarrierExecution {
    Completed(Vec<crate::capability::BatchCallOutcome>),
    ShortCircuit(CallBatchResult),
}

async fn execute_batch_with_barrier<H: TurnHost>(
    batch_deps: BatchDeps<'_>,
    host: &mut H,
    ctx: &mut Context,
    calls: &[CapabilityCall],
    caller: &Caller,
    signals: &CallSignals,
) -> Result<BarrierExecution> {
    match execute_batch(batch_deps, calls, caller, host.execution_mode(), signals).await {
        BatchOutcome::Completed(items) => Ok(BarrierExecution::Completed(items)),
        BatchOutcome::ImmediateBarrier { immediate_names } => {
            match host
                .on_immediate_barrier(&immediate_names, &signals.step_cancel)
                .await?
            {
                BarrierDecision::Rebase => {
                    Ok(BarrierExecution::ShortCircuit(CallBatchResult::NeedsRebase))
                }
                BarrierDecision::CancelBatch {
                    reason,
                    follow_up_note,
                } => {
                    record_skipped_results(host, ctx, calls, &reason, true).await?;
                    if let Some(note) = follow_up_note {
                        let _ = record_and_append_item(
                            host,
                            ctx,
                            EventKind::User {
                                parts: vec![Part::text(note)],
                            },
                            false,
                        )
                        .await?;
                    }
                    Ok(BarrierExecution::ShortCircuit(
                        CallBatchResult::CancelledBatch,
                    ))
                }
                BarrierDecision::ExecuteDirect => {
                    match execute_batch(batch_deps, calls, caller, ExecutionMode::Direct, signals)
                        .await
                    {
                        BatchOutcome::Completed(items) => Ok(BarrierExecution::Completed(items)),
                        BatchOutcome::ImmediateBarrier { .. } => {
                            Ok(BarrierExecution::ShortCircuit(CallBatchResult::NeedsRebase))
                        }
                    }
                }
            }
        }
    }
}

fn pair_observations<'a>(
    calls: &'a [CapabilityCall],
    result_kinds: &'a [EventKind],
) -> Vec<ObservedCall<'a>> {
    calls
        .iter()
        .zip(result_kinds.iter())
        .filter_map(|(call, kind)| match kind {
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
            let _ = record_and_append_item(host, ctx, warn_kind, false).await?;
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

async fn record_interrupted_turn<H: TurnHost>(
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
    record_and_append_item(host, ctx, partial_kind, true).await
}

async fn record_skipped_results<H: TurnHost>(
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
        let _ = record_and_append_item(host, ctx, kind, interrupted).await?;
    }
    Ok(())
}

async fn record_and_append_item<H: TurnHost>(
    host: &mut H,
    ctx: &mut Context,
    kind: EventKind,
    interrupted: bool,
) -> Result<Option<Event>> {
    let event = host.record_step_event(kind.clone(), interrupted).await?;
    ctx.items.push(kind);
    Ok(event)
}

/// Check message content and fallback text before prepending any sender attribution.
pub(crate) fn validate_message_parts(parts: &[Part]) -> Result<()> {
    proto::Presentation::from_message(parts)
        .map_err(|reason| KernelError::InvalidArgument(reason.to_owned()))?;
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
