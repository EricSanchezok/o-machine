// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-Body single-in-flight (`in-flight = 1`) Latest-Wins System-1 Cerebellum control loop:
//! - Consumes the newest atomic `BodyPerceptionFrame` (zero backlog accumulation).
//! - Enforces negotiated `max_rate_hz` cadence ceiling.
//! - Computes stable `prefix_cache_key` per `(body_id, directive_revision)`.
//! - Atomically verifies `(directive_revision, control_revision, state == CerebellumActive)` right
//!   before dispatching `body.execute` to prevent TOCTOU stale command execution.
//! - Applies configurable `HysteresisEvaluator` and 3-gate `EscalationGate`.
//! - Records every evaluated tick in `SessionRecorder`.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::contract::{
    ActionMode, BodyExecuteCommand, BodyExecutePayload, BodyExecuteStatus, BodyPerceptionFrame,
    CerebellumActionRequest, CerebellumChunkSpec, CerebellumDirectiveInput,
    CerebellumPerceptionInput, CerebellumStepRequest, Directive, EmbodiedEmergencySource,
    EmbodiedError, EscalationUrgency, HysteresisDecisionKind, SensoryCue, SessionState,
    SessionTraceEntry,
};
use crate::session::SessionCoordinator;
use crate::session::escalation::EscalationDecision;
use crate::session::hysteresis::{evaluate_axis_hysteresis, evaluate_discrete_hysteresis};
use crate::session::steady_state::{
    CommittedDecision, SteadyStateAction, compute_continuation_fingerprints,
};

const MAX_CARRIED_CUES: usize = 16;
const MAX_MERGED_CUES: usize = 12;
const CARRIED_CUE_TTL_MS: i64 = 15_000;

struct CarriedCue {
    cue: SensoryCue,
    observed_at_ms: i64,
}

struct LatestSlotState {
    latest: Option<BodyPerceptionFrame>,
    carried_cues: Vec<CarriedCue>,
}

/// Latest-Wins perception slot feeding one Body's single-in-flight control loop while preserving
/// transient `cues` across skipped frames.
pub(crate) struct LatestPerceptionSlot {
    state: StdMutex<LatestSlotState>,
    notify: Notify,
}

impl LatestPerceptionSlot {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: StdMutex::new(LatestSlotState {
                latest: None,
                carried_cues: Vec::new(),
            }),
            notify: Notify::new(),
        }
    }

    /// Replaces any unconsumed frame with `frame` (Latest-Wins), preserving transient cues from
    /// any overwritten frame, and wakes the control loop.
    pub(crate) fn push(&self, frame: BodyPerceptionFrame) {
        {
            let mut slot = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.latest.as_ref().is_some_and(|existing| {
                frame.sequence <= existing.sequence && existing.sequence > 0
            }) {
                return;
            }
            if let Some(prev) = slot.latest.replace(frame) {
                for cue in prev.cues {
                    let observed_at_ms = prev
                        .timestamp_ms
                        .saturating_sub(i64::try_from(cue.age_ms).unwrap_or(i64::MAX));
                    if let Some(existing) = slot
                        .carried_cues
                        .iter_mut()
                        .find(|c| c.cue.source == cue.source && c.cue.text == cue.text)
                    {
                        if observed_at_ms > existing.observed_at_ms {
                            existing.observed_at_ms = observed_at_ms;
                            existing.cue = cue;
                        }
                    } else {
                        slot.carried_cues.push(CarriedCue {
                            cue,
                            observed_at_ms,
                        });
                    }
                }
                let cutoff = prev.timestamp_ms.saturating_sub(CARRIED_CUE_TTL_MS);
                slot.carried_cues.retain(|c| c.observed_at_ms >= cutoff);
                if slot.carried_cues.len() > MAX_CARRIED_CUES {
                    let overflow = slot.carried_cues.len() - MAX_CARRIED_CUES;
                    slot.carried_cues.drain(0..overflow);
                }
            }
        }
        self.notify.notify_one();
    }

    /// Takes the latest unconsumed frame if present, merging any cues carried across skipped frames.
    pub(crate) fn take(&self) -> Option<BodyPerceptionFrame> {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut frame = slot.latest.take()?;
        let carried = std::mem::take(&mut slot.carried_cues);
        if !carried.is_empty() {
            let cutoff = frame.timestamp_ms.saturating_sub(CARRIED_CUE_TTL_MS);
            let mut merged: Vec<(i64, SensoryCue)> = Vec::new();
            for item in carried {
                if item.observed_at_ms < cutoff {
                    continue;
                }
                let age_ms = u64::try_from(
                    frame
                        .timestamp_ms
                        .saturating_sub(item.observed_at_ms)
                        .max(0),
                )
                .unwrap_or(0);
                merged.push((
                    item.observed_at_ms,
                    SensoryCue {
                        source: item.cue.source,
                        text: item.cue.text,
                        age_ms,
                    },
                ));
            }
            for cue in frame.cues {
                let observed_at_ms = frame
                    .timestamp_ms
                    .saturating_sub(i64::try_from(cue.age_ms).unwrap_or(i64::MAX));
                if let Some((prev_ts, prev_cue)) = merged
                    .iter_mut()
                    .find(|(_, c)| c.source == cue.source && c.text == cue.text)
                {
                    if observed_at_ms >= *prev_ts {
                        *prev_ts = observed_at_ms;
                        *prev_cue = cue;
                    }
                } else {
                    merged.push((observed_at_ms, cue));
                }
            }
            merged.sort_by_key(|(ts, _)| *ts);
            let start = merged.len().saturating_sub(MAX_MERGED_CUES);
            frame.cues = merged.into_iter().skip(start).map(|(_, cue)| cue).collect();
        }
        Some(frame)
    }

    /// If a newer perception arrived while pacing, returns the newer frame with any cues from
    /// `earlier` preserved; otherwise returns `earlier` unchanged.
    pub(crate) fn take_newer_merging(&self, earlier: BodyPerceptionFrame) -> BodyPerceptionFrame {
        let Some(mut newer) = self.take() else {
            return earlier;
        };
        if earlier.cues.is_empty() {
            return newer;
        }
        let cutoff = newer.timestamp_ms.saturating_sub(CARRIED_CUE_TTL_MS);
        let mut merged: Vec<(i64, SensoryCue)> = Vec::new();
        for cue in earlier.cues {
            let observed_at_ms = earlier
                .timestamp_ms
                .saturating_sub(i64::try_from(cue.age_ms).unwrap_or(i64::MAX));
            if observed_at_ms < cutoff {
                continue;
            }
            let age_ms = u64::try_from(newer.timestamp_ms.saturating_sub(observed_at_ms).max(0))
                .unwrap_or(0);
            merged.push((
                observed_at_ms,
                SensoryCue {
                    source: cue.source,
                    text: cue.text,
                    age_ms,
                },
            ));
        }
        for cue in newer.cues {
            let observed_at_ms = newer
                .timestamp_ms
                .saturating_sub(i64::try_from(cue.age_ms).unwrap_or(i64::MAX));
            if let Some((prev_ts, prev_cue)) = merged
                .iter_mut()
                .find(|(_, c)| c.source == cue.source && c.text == cue.text)
            {
                if observed_at_ms >= *prev_ts {
                    *prev_ts = observed_at_ms;
                    *prev_cue = cue;
                }
            } else {
                merged.push((observed_at_ms, cue));
            }
        }
        merged.sort_by_key(|(ts, _)| *ts);
        let start = merged.len().saturating_sub(MAX_MERGED_CUES);
        newer.cues = merged.into_iter().skip(start).map(|(_, cue)| cue).collect();
        newer
    }

    /// Discards any queued perception frame and carried cues across `ActionChunk` or reconnect.
    pub(crate) fn clear_stale(&self) {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.latest = None;
        slot.carried_cues.clear();
    }

    /// Wakes the control loop (for example after `set_directive` or `unlock`).
    pub(crate) fn wake(&self) {
        self.notify.notify_one();
    }

    /// Waits until notified.
    pub(crate) async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// Spawns the single-in-flight control loop task for `body_id`.
#[must_use]
pub(crate) fn spawn_body_control_loop(
    body_id: String,
    coordinator: Arc<SessionCoordinator>,
    slot: Arc<LatestPerceptionSlot>,
    shutdown: sdk::CancelToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        debug!(body_id = %body_id, "embodied single-in-flight control loop started");
        let mut last_tick_started: Option<Instant> = None;

        loop {
            if shutdown.is_cancelled() {
                break;
            }

            // Do not discard cached perceptions while idle/paused; keep the newest frame ready
            // so `set_directive` or Turn-Scoped Yield expiry reacts immediately upon waking.
            if !coordinator.is_cerebellum_active(&body_id) {
                if let Some(wait_ms) = coordinator.poll_brain_turn_yield_wait_ms(&body_id) {
                    if wait_ms == 0 {
                        continue;
                    }
                    let woke = shutdown
                        .run_until_cancelled(async {
                            tokio::select! {
                                () = slot.notified() => {}
                                () = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                            }
                        })
                        .await;
                    if woke.is_none() {
                        break;
                    }
                    let _ = coordinator.poll_brain_turn_yield_wait_ms(&body_id);
                    continue;
                }
                if shutdown
                    .run_until_cancelled(slot.notified())
                    .await
                    .is_none()
                {
                    break;
                }
                continue;
            }

            let maybe_frame = slot.take();
            let Some(frame) = maybe_frame else {
                if shutdown
                    .run_until_cancelled(slot.notified())
                    .await
                    .is_none()
                {
                    break;
                }
                continue;
            };

            // Enforce negotiated max_rate_hz cadence ceiling.
            let max_rate_hz = coordinator.effective_max_rate_hz(&body_id).max(1);
            let min_interval = Duration::from_millis((1_000_u64 / u64::from(max_rate_hz)).max(1));
            if let Some(prev) = last_tick_started {
                let elapsed = prev.elapsed();
                if elapsed < min_interval {
                    let wait = min_interval.saturating_sub(elapsed);
                    if shutdown
                        .run_until_cancelled(tokio::time::sleep(wait))
                        .await
                        .is_none()
                    {
                        break;
                    }
                    // After pacing sleep, check if an even newer perception arrived (Latest-Wins)
                    // while preserving transient cues from the superseded frame.
                    let chosen = slot.take_newer_merging(frame);
                    last_tick_started = Some(Instant::now());
                    process_single_tick(&coordinator, &body_id, &slot, chosen).await;
                    continue;
                }
            }

            last_tick_started = Some(Instant::now());
            process_single_tick(&coordinator, &body_id, &slot, frame).await;
        }

        debug!(body_id = %body_id, "embodied single-in-flight control loop stopped");
    })
}

#[allow(clippy::too_many_lines)]
async fn process_single_tick(
    coordinator: &Arc<SessionCoordinator>,
    body_id: &str,
    slot: &Arc<LatestPerceptionSlot>,
    frame: BodyPerceptionFrame,
) {
    let Some(ctx) = coordinator.prepare_control_tick(body_id, &frame).await else {
        return;
    };

    // Resolve frames only when Cerebellum declares `supports_vision = true`.
    let frames = if ctx.resolved.spec.supports_vision {
        coordinator.resolve_cerebellum_frames(body_id, &frame.frames)
    } else {
        Vec::new()
    };

    let chunk_spec = if ctx.resolved.action_mode == ActionMode::ActionChunk {
        ctx.handshake
            .action_space_spec
            .as_ref()
            .map(|space| CerebellumChunkSpec {
                action_space_id: space.action_space_id.clone(),
                dt_ms: space.dt_ms,
                horizon: space.horizon,
                rtc_frozen_prefix: ctx.rtc_frozen_prefix.clone(),
            })
    } else {
        None
    };

    let budget_ms = ctx
        .resolved
        .spec
        .timeout_ms
        .unwrap_or(ctx.runtime_cfg.default_cerebellum_timeout_ms);

    let body_guidance = ctx
        .handshake
        .cerebellum_guidance
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut step_req = CerebellumStepRequest {
        request_id: String::new(),
        session_id: ctx
            .resolved
            .spec
            .stateful_session
            .then_some(ctx.remote_session_id.clone()),
        body_id: body_id.to_owned(),
        directive_revision: ctx.directive.directive_revision,
        step_sequence: 0,
        prefix_cache_key: compute_prefix_cache_key(
            body_id,
            body_guidance.as_deref(),
            &ctx.directive,
        ),
        budget_ms,
        body_guidance,
        directive: CerebellumDirectiveInput {
            intent: ctx.directive.intent.clone(),
            rules: ctx.directive.rules.clone(),
            params: ctx.directive.params.clone(),
        },
        perception: CerebellumPerceptionInput {
            sequence: frame.sequence,
            timestamp_ms: frame.timestamp_ms,
            summary_text: frame.summary_text.clone(),
            state: frame.state.clone(),
            tensors: frame.tensors.clone(),
            frames,
            cues: frame.cues.clone(),
            active_execution: frame.active_execution.clone(),
        },
        action_request: CerebellumActionRequest {
            topics: frame
                .projection
                .as_ref()
                .map(|p| p.topics.clone())
                .unwrap_or_default(),
            mode: ctx.resolved.action_mode,
            options: frame.options.clone(),
            decision_axes: frame.projection.as_ref().map_or_else(
                || ctx.handshake.decision_axes.clone(),
                |p| p.decision_axes.clone(),
            ),
            escalation_codes: frame.projection.as_ref().map_or_else(
                || ctx.handshake.escalation_codes.clone(),
                |p| p.topics.keys().cloned().collect(),
            ),
            chunk_spec,
        },
        recent_steps: ctx.recent_steps.clone(),
    };

    // Domain-agnostic local continuation: substantive steady state, single-option quiet holding,
    // and event-driven smooth-cruise throttling hold the committed decision locally (0ms, 0 tokens)
    // with periodic local `body.execute` keepalives and 0ms immediate wakeup on any change.
    let continuation_fps =
        compute_continuation_fingerprints(&step_req, frame.control_revision, &ctx.resolved.spec.id);
    match coordinator.try_steady_state_continuation(
        body_id,
        step_req.action_request.mode,
        ctx.directive.directive_revision,
        frame.control_revision,
        &ctx.resolved.spec.id,
        continuation_fps,
        &frame.options,
        &step_req.action_request.decision_axes,
        frame.active_execution.as_ref(),
    ) {
        SteadyStateAction::CoastSilent => return,
        SteadyStateAction::CoastWithKeepalive {
            step_sequence: entry_step_seq,
            record_entry_trace,
            mode: coast_mode,
            decision,
        } => {
            let mut execute_sequence: Option<u64> = None;
            let mut execute_status: Option<BodyExecuteStatus> = None;
            if let Some(exec_seq) = coordinator.claim_execute_sequence_if_active(
                body_id,
                ctx.directive.directive_revision,
                frame.control_revision,
            ) {
                let now_ms = coordinator.now_ms();
                let valid_until_ms = now_ms.saturating_add(
                    i64::try_from(budget_ms.saturating_mul(3).max(1_500)).unwrap_or(1_500),
                );
                let cmd = BodyExecuteCommand {
                    control_revision: frame.control_revision,
                    source_perception_sequence: frame.sequence,
                    directive_revision: ctx.directive.directive_revision,
                    sequence: exec_seq,
                    valid_until_ms,
                    payload: BodyExecutePayload::Discrete {
                        option_id: decision.option_id.clone(),
                        axis_choices: decision.axis_choices.clone(),
                        params: decision.params.clone(),
                    },
                };
                let ack_rx = coordinator.register_execute_ack(body_id, exec_seq).await;
                if let Err(err) = ctx.handle.execute(cmd).await {
                    warn!(body_id = %body_id, error = %err, "steady-state keepalive body.execute failed");
                    coordinator.reset_steady_state(body_id);
                } else {
                    execute_sequence = Some(exec_seq);
                    let ack_wait_ms = budget_ms.clamp(250, 1_500);
                    if let Some(Ok(Ok(ack))) = ctx
                        .step_cancel
                        .run_until_cancelled(tokio::time::timeout(
                            Duration::from_millis(ack_wait_ms),
                            ack_rx,
                        ))
                        .await
                    {
                        execute_status = Some(ack.status);
                    }
                    if execute_status != Some(BodyExecuteStatus::Accepted) {
                        coordinator.reset_steady_state(body_id);
                    }
                }
                if execute_status.is_none() {
                    coordinator
                        .cancel_pending_execute_ack(body_id, exec_seq)
                        .await;
                }
            } else {
                coordinator.reset_steady_state(body_id);
            }

            if record_entry_trace && let Some(step_seq) = entry_step_seq {
                coordinator.record_trace(
                    body_id,
                    SessionTraceEntry {
                        usage: None,
                        axis_choices: decision.axis_choices,
                        frame_age_ms: Some(
                            coordinator
                                .now_ms()
                                .saturating_sub(frame.timestamp_ms)
                                .max(0),
                        ),
                        timestamp_ms: coordinator.now_ms(),
                        body_id: body_id.to_owned(),
                        directive_revision: ctx.directive.directive_revision,
                        step_sequence: step_seq,
                        perception_sequence: frame.sequence,
                        cerebellum_id: decision.cerebellum_id,
                        latency_ms: 0,
                        option_count: frame.options.len(),
                        selected_option_id: Some(decision.option_id),
                        top1_probability: None,
                        normalized_entropy: None,
                        disposition: HysteresisDecisionKind::SteadyStateContinued,
                        execute_status,
                        execute_sequence,
                        escalation_code: None,
                        note: Some(coast_mode.entry_note().to_owned()),
                    },
                );
            }
            return;
        }
        SteadyStateAction::EvaluateRemote => {}
    }

    let Some(step_sequence) = coordinator.commit_cerebellum_step_sequence(
        body_id,
        ctx.directive.directive_revision,
        &ctx.resolved.spec.id,
    ) else {
        return;
    };
    step_req.step_sequence = step_sequence;
    step_req.request_id = format!("req_{body_id}_{step_sequence}");

    let response = match coordinator
        .execute_cerebellum_step(
            &ctx.resolved,
            &ctx.handshake,
            &step_req,
            &ctx.remote_session_id,
            ctx.runtime_cfg.default_cerebellum_timeout_ms,
            ctx.runtime_cfg.circuit_breaker_threshold,
            &ctx.step_cancel,
        )
        .await
    {
        Ok(resp) => resp,
        Err(step_err) if matches!(step_err.error, EmbodiedError::Cancelled) => return,
        Err(step_err) => {
            coordinator.reset_steady_state(body_id);
            warn!(
                body_id = %body_id,
                cerebellum_id = %step_err.cerebellum_id,
                exhausted = step_err.exhausted,
                error = %step_err.error,
                "remote cerebellum step failed"
            );
            coordinator
                .record_failed_step(
                    body_id,
                    ctx.directive.directive_revision,
                    step_sequence,
                    frame.sequence,
                    &step_err.cerebellum_id,
                    frame.options.len(),
                    &step_err.error.to_string(),
                    step_err.exhausted,
                )
                .await;
            return;
        }
    };

    if response.cerebellum_id != ctx.resolved.spec.id {
        coordinator.record_executed_cerebellum(
            body_id,
            ctx.directive.directive_revision,
            &response.cerebellum_id,
        );
    }

    // Optimistic version check & S1/S2 arbitration AFTER remote RTT completes.
    let (current_rev, current_state, current_control_rev) =
        coordinator.current_revisions_and_state(body_id);
    if response.directive_revision != current_rev
        || current_control_rev != Some(frame.control_revision)
    {
        let reason_note = if response.directive_revision == current_rev {
            format!(
                "dropped stale control_revision {} != current {:?}",
                frame.control_revision, current_control_rev
            )
        } else {
            format!(
                "dropped stale directive_revision {} != current {}",
                response.directive_revision, current_rev
            )
        };
        coordinator.record_stale_drop(
            body_id,
            SessionTraceEntry {
                usage: response.usage.clone(),
                axis_choices: response.decision.axis_choices.clone(),
                frame_age_ms: Some(
                    coordinator
                        .now_ms()
                        .saturating_sub(frame.timestamp_ms)
                        .max(0),
                ),
                timestamp_ms: coordinator.now_ms(),
                body_id: body_id.to_owned(),
                directive_revision: response.directive_revision,
                step_sequence,
                perception_sequence: frame.sequence,
                cerebellum_id: response.cerebellum_id.clone(),
                latency_ms: response.latency_ms,
                option_count: frame.options.len(),
                selected_option_id: response.decision.selected_option_id.clone(),
                top1_probability: response.confidence.top1_probability,
                normalized_entropy: response.confidence.normalized_entropy,
                disposition: HysteresisDecisionKind::DroppedStaleRevision,
                execute_status: None,
                execute_sequence: None,
                escalation_code: response.escalation.code.clone(),
                note: Some(reason_note),
            },
        );
        return;
    }

    if current_state == SessionState::BrainToolActive {
        // S1 normal output suppressed while Brain System-2 domain tool runs; still honor Urgent escalation!
        let urgent_esc = (response.escalation.urgency == EscalationUrgency::Urgent
            && response.escalation.code.is_some())
        .then(|| EscalationDecision {
            code: response
                .escalation
                .code
                .clone()
                .unwrap_or_else(|| "emergency".to_owned()),
            urgency: EscalationUrgency::Urgent,
            halt_cerebellum: true,
            reason: response
                .escalation
                .reason
                .clone()
                .unwrap_or_else(|| "urgent cerebellum escalation during Brain tool".to_owned()),
            frame_id: None,
            frame: None,
        });

        coordinator.record_trace(
            body_id,
            SessionTraceEntry {
                usage: response.usage.clone(),
                axis_choices: response.decision.axis_choices.clone(),
                frame_age_ms: Some(
                    coordinator
                        .now_ms()
                        .saturating_sub(frame.timestamp_ms)
                        .max(0),
                ),
                timestamp_ms: coordinator.now_ms(),
                body_id: body_id.to_owned(),
                directive_revision: response.directive_revision,
                step_sequence,
                perception_sequence: frame.sequence,
                cerebellum_id: response.cerebellum_id.clone(),
                latency_ms: response.latency_ms,
                option_count: frame.options.len(),
                selected_option_id: response.decision.selected_option_id.clone(),
                top1_probability: response.confidence.top1_probability,
                normalized_entropy: response.confidence.normalized_entropy,
                disposition: HysteresisDecisionKind::SuppressedByBrainTool,
                execute_status: None,
                execute_sequence: None,
                escalation_code: urgent_esc.as_ref().map(|e| e.code.clone()),
                note: Some("suppressed normal S1 output while Brain tool active".to_owned()),
            },
        );

        if let Some(decision) = urgent_esc {
            coordinator
                .dispatch_escalation(body_id, decision, EmbodiedEmergencySource::Escalation)
                .await;
        }
        return;
    }

    if current_state != SessionState::CerebellumActive {
        return;
    }

    // Bodies with wide equal-value menus may explicitly opt out of Gate-2 confidence escalation
    // via `BodyProjection.suppress_confidence_escalation`, relying on `projection.topics` + stalls.
    let suppressed_confidence = crate::contract::CerebellumConfidence::default();
    let confidence = if frame
        .projection
        .as_ref()
        .is_some_and(|p| p.suppress_confidence_escalation)
    {
        &suppressed_confidence
    } else {
        &response.confidence
    };
    let escalation_decision = coordinator.evaluate_step_escalation(
        body_id,
        &response.escalation,
        confidence,
        frame.active_execution.as_ref(),
        response.decision.stop_probability,
    );

    let halt_before_execute = escalation_decision
        .as_ref()
        .is_some_and(|e| e.halt_cerebellum);

    // Evaluate hysteresis and optionally dispatch `body.execute` after an atomic pre-execute check.
    let mut execute_sequence: Option<u64> = None;
    let mut execute_status = None;
    let mut trace_note: Option<String> = None;
    let mut effective_axis_choices = response.decision.axis_choices.clone();
    let disposition = if halt_before_execute {
        HysteresisDecisionKind::HaltedByEscalation
    } else {
        match response.decision.mode {
            ActionMode::DiscreteChoice | ActionMode::StructuredCommand => {
                if let Some(ref option_id) = response.decision.selected_option_id {
                    let disp = evaluate_discrete_hysteresis(
                        option_id,
                        frame.active_execution.as_ref(),
                        &frame.options,
                        &response.confidence,
                        ctx.hysteresis,
                    );
                    if matches!(
                        disp,
                        HysteresisDecisionKind::Executed | HysteresisDecisionKind::Preempted
                    ) {
                        let now_ms = coordinator.now_ms();
                        let (filtered_axes, next_commits) = evaluate_axis_hysteresis(
                            &step_req.action_request.decision_axes,
                            &response.decision.axis_choices,
                            &response.decision.axis_probabilities,
                            &ctx.axis_commits,
                            disp == HysteresisDecisionKind::Preempted,
                            now_ms,
                        );
                        effective_axis_choices = filtered_axes;
                        if let Some(exec_seq) = coordinator
                            .claim_execute_sequence_and_axes_if_active(
                                body_id,
                                current_rev,
                                frame.control_revision,
                                next_commits,
                            )
                        {
                            let valid_until_ms = now_ms.saturating_add(
                                i64::try_from(budget_ms.saturating_mul(3).max(1_500))
                                    .unwrap_or(1_500),
                            );
                            let cmd = BodyExecuteCommand {
                                control_revision: frame.control_revision,
                                source_perception_sequence: frame.sequence,
                                directive_revision: current_rev,
                                sequence: exec_seq,
                                valid_until_ms,
                                payload: BodyExecutePayload::Discrete {
                                    option_id: option_id.clone(),
                                    axis_choices: effective_axis_choices.clone(),
                                    params: response.decision.params.clone(),
                                },
                            };
                            let ack_rx = coordinator.register_execute_ack(body_id, exec_seq).await;
                            if let Err(err) = ctx.handle.execute(cmd).await {
                                warn!(body_id = %body_id, error = %err, "body.execute failed");
                            } else {
                                execute_sequence = Some(exec_seq);
                                let ack_wait_ms = budget_ms.clamp(250, 1_500);
                                if let Some(Ok(Ok(ack))) = ctx
                                    .step_cancel
                                    .run_until_cancelled(tokio::time::timeout(
                                        Duration::from_millis(ack_wait_ms),
                                        ack_rx,
                                    ))
                                    .await
                                {
                                    execute_status = Some(ack.status);
                                }
                            }
                            if execute_status.is_none() {
                                coordinator
                                    .cancel_pending_execute_ack(body_id, exec_seq)
                                    .await;
                            }
                            disp
                        } else {
                            trace_note = Some(
                                "dropped before dispatch: session state or revision changed"
                                    .to_owned(),
                            );
                            HysteresisDecisionKind::DroppedStaleRevision
                        }
                    } else {
                        disp
                    }
                } else {
                    HysteresisDecisionKind::Executed
                }
            }
            ActionMode::ActionChunk => {
                if let Some(ref chunk) = response.decision.action_chunk {
                    if let Some(exec_seq) = coordinator.claim_execute_sequence_if_active(
                        body_id,
                        current_rev,
                        frame.control_revision,
                    ) {
                        let valid_until_ms = coordinator.now_ms().saturating_add(
                            i64::try_from(budget_ms.saturating_mul(3).max(1_500)).unwrap_or(1_500),
                        );
                        let cmd = BodyExecuteCommand {
                            control_revision: frame.control_revision,
                            source_perception_sequence: frame.sequence,
                            directive_revision: current_rev,
                            sequence: exec_seq,
                            valid_until_ms,
                            payload: BodyExecutePayload::ActionChunk {
                                chunk_id: chunk.chunk_id.clone(),
                                dt_ms: chunk.dt_ms,
                                action_space_id: chunk.action_space_id.clone(),
                                steps: chunk.steps.clone(),
                            },
                        };
                        // Discard any pre-execution keepalive/periodic perception captured while
                        // the remote VLA call was in flight, then wait lock-step for `execute_ack`.
                        slot.clear_stale();
                        let ack_rx = coordinator.register_execute_ack(body_id, exec_seq).await;
                        if let Err(err) = ctx.handle.execute(cmd).await {
                            coordinator
                                .cancel_pending_execute_ack(body_id, exec_seq)
                                .await;
                            warn!(body_id = %body_id, error = %err, "body.execute action_chunk failed");
                        } else {
                            execute_sequence = Some(exec_seq);
                            let chunk_span_ms =
                                u64::from(chunk.dt_ms).saturating_mul(chunk.steps.len() as u64);
                            let ack_timeout = Duration::from_millis(
                                chunk_span_ms.saturating_add(2_000).clamp(500, 15_000),
                            );
                            let ack_wait = ctx
                                .step_cancel
                                .run_until_cancelled(tokio::time::timeout(ack_timeout, ack_rx))
                                .await;
                            if let Some(Ok(Ok(ack))) = ack_wait {
                                execute_status = Some(ack.status);
                                if ack.status == crate::contract::BodyExecuteStatus::Accepted {
                                    coordinator.record_action_chunk_dispatch(
                                        body_id,
                                        chunk.dt_ms,
                                        chunk.steps.clone(),
                                        response.latency_ms,
                                    );
                                }
                            } else {
                                coordinator
                                    .cancel_pending_execute_ack(body_id, exec_seq)
                                    .await;
                            }
                        }
                        HysteresisDecisionKind::Executed
                    } else {
                        trace_note = Some(
                            "dropped action_chunk before dispatch: session state or revision changed"
                                .to_owned(),
                        );
                        HysteresisDecisionKind::DroppedStaleRevision
                    }
                } else {
                    HysteresisDecisionKind::Executed
                }
            }
        }
    };

    let steady_decision = (matches!(
        response.decision.mode,
        ActionMode::DiscreteChoice | ActionMode::StructuredCommand
    ) && matches!(
        disposition,
        HysteresisDecisionKind::Executed | HysteresisDecisionKind::Preempted
    ) && execute_sequence.is_some()
        && escalation_decision.is_none()
        && !frame.active_execution.as_ref().is_some_and(|a| a.stalled)
        && execute_status.is_none_or(|s| s == BodyExecuteStatus::Accepted))
    .then(|| {
        response
            .decision
            .selected_option_id
            .as_ref()
            .map(|option_id| CommittedDecision {
                directive_revision: current_rev,
                control_revision: frame.control_revision,
                cerebellum_id: response.cerebellum_id.clone(),
                option_id: option_id.clone(),
                axis_choices: effective_axis_choices.clone(),
                params: response.decision.params.clone(),
            })
    })
    .flatten();

    let committed_fps = if response.cerebellum_id == ctx.resolved.spec.id {
        continuation_fps
    } else {
        compute_continuation_fingerprints(
            &step_req,
            frame.control_revision,
            &response.cerebellum_id,
        )
    };

    coordinator.record_trace(
        body_id,
        SessionTraceEntry {
            usage: response.usage.clone(),
            axis_choices: effective_axis_choices,
            frame_age_ms: Some(
                coordinator
                    .now_ms()
                    .saturating_sub(frame.timestamp_ms)
                    .max(0),
            ),
            timestamp_ms: coordinator.now_ms(),
            body_id: body_id.to_owned(),
            directive_revision: response.directive_revision,
            step_sequence,
            perception_sequence: frame.sequence,
            cerebellum_id: response.cerebellum_id.clone(),
            latency_ms: response.latency_ms,
            option_count: frame.options.len(),
            selected_option_id: response.decision.selected_option_id.clone(),
            top1_probability: response.confidence.top1_probability,
            normalized_entropy: response.confidence.normalized_entropy,
            disposition,
            execute_status,
            execute_sequence,
            escalation_code: escalation_decision.as_ref().map(|e| e.code.clone()),
            note: trace_note,
        },
    );

    if let Some(committed) = steady_decision {
        coordinator.record_steady_state_sample(
            body_id,
            committed_fps,
            committed,
            frame.active_execution.as_ref(),
        );
    } else {
        coordinator.reset_steady_state(body_id);
    }

    if let Some(decision) = escalation_decision {
        coordinator
            .dispatch_escalation(body_id, decision, EmbodiedEmergencySource::Escalation)
            .await;
    }
}

/// Computes a deterministic `sha256:...` prefix cache key stable while
/// `(body_id, body_guidance, directive)` remains constant.
#[must_use]
pub(crate) fn compute_prefix_cache_key(
    body_id: &str,
    body_guidance: Option<&str>,
    directive: &Directive,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body_id.as_bytes());
    if let Some(guidance) = body_guidance.map(str::trim).filter(|s| !s.is_empty()) {
        hasher.update(b"\0guidance:");
        hasher.update(guidance.as_bytes());
    }
    hasher.update(b":");
    hasher.update(directive.directive_revision.to_le_bytes());
    hasher.update(b":");
    hasher.update(directive.intent.as_bytes());
    for rule in &directive.rules {
        hasher.update(b"\n");
        hasher.update(rule.as_bytes());
    }
    if let Ok(params_bytes) = serde_json::to_vec(&directive.params) {
        hasher.update(b"\0");
        hasher.update(&params_bytes);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(7 + 64);
    hex.push_str("sha256:");
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}
