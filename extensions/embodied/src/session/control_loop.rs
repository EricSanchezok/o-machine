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
    ActionMode, BodyExecuteCommand, BodyExecutePayload, BodyPerceptionFrame,
    CerebellumActionRequest, CerebellumChunkSpec, CerebellumDirectiveInput,
    CerebellumPerceptionInput, CerebellumStepRequest, Directive, EmbodiedEmergencySource,
    EmbodiedError, EscalationUrgency, HysteresisDecisionKind, SessionState, SessionTraceEntry,
};
use crate::session::SessionCoordinator;
use crate::session::escalation::EscalationDecision;
use crate::session::hysteresis::evaluate_discrete_hysteresis;

/// Latest-Wins perception slot feeding one Body's single-in-flight control loop.
pub(crate) struct LatestPerceptionSlot {
    latest: StdMutex<Option<BodyPerceptionFrame>>,
    notify: Notify,
}

impl LatestPerceptionSlot {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            latest: StdMutex::new(None),
            notify: Notify::new(),
        }
    }

    /// Replaces any unconsumed frame with `frame` (Latest-Wins) and wakes the control loop.
    pub(crate) fn push(&self, frame: BodyPerceptionFrame) {
        {
            let mut slot = self
                .latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.as_ref().is_some_and(|existing| {
                frame.sequence <= existing.sequence && existing.sequence > 0
            }) {
                return;
            }
            *slot = Some(frame);
        }
        self.notify.notify_one();
    }

    /// Takes the latest unconsumed frame if present.
    pub(crate) fn take(&self) -> Option<BodyPerceptionFrame> {
        self.latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Discards any queued perception frame captured before a newly dispatched `ActionChunk` or
    /// across transport reconnect / supersede.
    pub(crate) fn clear_stale(&self) {
        *self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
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
            // so `set_directive` reacts immediately upon waking the loop.
            if !coordinator.is_cerebellum_active(&body_id) {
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
                    // After pacing sleep, check if an even newer perception arrived (Latest-Wins).
                    if let Some(newer) = slot.take() {
                        last_tick_started = Some(Instant::now());
                        process_single_tick(&coordinator, &body_id, &slot, newer).await;
                        continue;
                    }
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

    let step_req = CerebellumStepRequest {
        request_id: format!("req_{}_{}", body_id, ctx.step_sequence),
        session_id: ctx
            .resolved
            .spec
            .stateful_session
            .then_some(ctx.remote_session_id.clone()),
        body_id: body_id.to_owned(),
        directive_revision: ctx.directive.directive_revision,
        step_sequence: ctx.step_sequence,
        prefix_cache_key: compute_prefix_cache_key(body_id, &ctx.directive),
        budget_ms,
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
    };

    let response = match coordinator
        .execute_cerebellum_step(
            &ctx.resolved,
            &ctx.handshake,
            &step_req,
            ctx.runtime_cfg.default_cerebellum_timeout_ms,
            ctx.runtime_cfg.circuit_breaker_threshold,
            &ctx.step_cancel,
        )
        .await
    {
        Ok(resp) => resp,
        Err(EmbodiedError::Cancelled) => return,
        Err(err) => {
            warn!(
                body_id = %body_id,
                cerebellum_id = %ctx.resolved.spec.id,
                error = %err,
                "remote cerebellum step failed"
            );
            coordinator
                .record_failed_step(
                    body_id,
                    ctx.directive.directive_revision,
                    ctx.step_sequence,
                    frame.sequence,
                    &ctx.resolved.spec.id,
                    frame.options.len(),
                    &err.to_string(),
                )
                .await;
            return;
        }
    };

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
                step_sequence: ctx.step_sequence,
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
                step_sequence: ctx.step_sequence,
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
                        if let Some(exec_seq) = coordinator.claim_execute_sequence_if_active(
                            body_id,
                            current_rev,
                            frame.control_revision,
                        ) {
                            let valid_until_ms = coordinator.now_ms().saturating_add(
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
                                    axis_choices: response.decision.axis_choices.clone(),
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
            step_sequence: ctx.step_sequence,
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

    if let Some(decision) = escalation_decision {
        coordinator
            .dispatch_escalation(body_id, decision, EmbodiedEmergencySource::Escalation)
            .await;
    }
}

/// Computes a deterministic `sha256:...` prefix cache key stable while `(body_id, directive)`
/// remains constant.
#[must_use]
pub(crate) fn compute_prefix_cache_key(body_id: &str, directive: &Directive) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body_id.as_bytes());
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
