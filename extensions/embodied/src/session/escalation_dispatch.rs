// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Escalation dispatch, directive TTL expiration, and Cerebellum-unavailable fallback handling.
//!
//! Atomically advances `directive_revision` before issuing `body.control`, clears persisted
//! `work:<body_id>` on halting escalations, enforces `operator_safety_locked` on `Urgent`
//! escalations when `effective_require_safety_unlock` applies, and identifies each admitted notice.

use proto::event::Part;
use sdk::CancelToken;
use tracing::warn;

use crate::contract::{
    BodyControlCommand, BodyControlMode, EmbodiedEmergencySource, EmbodiedSessionChangeKind,
    EmbodiedSessionEmergencySignal, EmbodiedSessionEscalatedSignal, EscalationUrgency,
    SIGNAL_SUFFIX_SESSION_EMERGENCY, SIGNAL_SUFFIX_SESSION_ESCALATED, SessionState,
    sanitize_untrusted_text, wrap_untrusted_body_telemetry,
};
use crate::host_port::emit_typed_signal;
use crate::session::SessionCoordinator;
use crate::session::escalation::EscalationDecision;

fn format_stage_expiry_reason(ttl_secs: Option<u64>, intent: Option<&str>) -> String {
    match (ttl_secs, intent) {
        (Some(secs), Some(intent)) => format!(
            "stage timer expired after {secs}s (previous goal: '{intent}'); body resumed default standby — set a new directive only if further action is needed, and omit ttl_secs for open-ended standby"
        ),
        (Some(secs), None) => format!(
            "stage timer expired after {secs}s; body resumed default standby — set a new directive only if further action is needed, and omit ttl_secs for open-ended standby"
        ),
        (None, Some(intent)) => format!(
            "stage timer expired (previous goal: '{intent}'); body resumed default standby — set a new directive only if further action is needed, and omit ttl_secs for open-ended standby"
        ),
        (None, None) => "stage timer expired; body resumed default standby — set a new directive only if further action is needed, and omit ttl_secs for open-ended standby".to_owned(),
    }
}

pub(crate) struct AdmittedEscalation {
    decision: EscalationDecision,
    emergency_source: EmbodiedEmergencySource,
    bound_bot: Option<proto::BotId>,
    revision: u64,
    summary_preview: Option<String>,
    halt_cmd: Option<BodyControlCommand>,
    reset_pair: Option<(String, String)>,
    state_halted: bool,
}

struct ExpiredDirectiveTransition {
    rev: u64,
    resumed_default: bool,
    expired_was_brain_directive: bool,
    expired_ttl_secs: Option<u64>,
    expired_intent: Option<String>,
    reset_pair: Option<(String, String)>,
    slot: std::sync::Arc<crate::session::control_loop::LatestPerceptionSlot>,
}

impl SessionCoordinator {
    fn transition_expired_directive(
        &self,
        body_id: &str,
        revision: u64,
        default_intent: Option<&str>,
        can_resolve_cerebellum: bool,
    ) -> Option<ExpiredDirectiveTransition> {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = sessions.get_mut(body_id)?;
        if s.directive_revision != revision
            || s.directive.is_none()
            || s.is_safety_locked()
            || matches!(
                s.state,
                SessionState::Detached | SessionState::PausedByHuman | SessionState::EmergencyHold
            )
        {
            return None;
        }
        let expired_was_brain_directive = !s.is_default_activity;
        let expired_ttl_secs = s.directive.as_ref().and_then(|d| d.ttl_secs);
        let expired_intent = s
            .directive
            .as_ref()
            .map(|d| sanitize_untrusted_text(&d.intent, 120));
        let can_run_default =
            default_intent.is_some() && !s.is_safety_locked() && can_resolve_cerebellum;
        let next_state = s.idle_or_locked_state();
        let rev = s.halt_actuation(next_state, false, true, None);
        let resumed_default = if can_run_default && let Some(intent) = default_intent {
            s.start_default_activity(intent, self.now_ms())
        } else {
            false
        };
        let reset_pair = (!resumed_default)
            .then(|| {
                s.active_cerebellum_id
                    .clone()
                    .map(|cid| (cid, s.remote_session_id.clone()))
            })
            .flatten();
        Some(ExpiredDirectiveTransition {
            rev,
            resumed_default,
            expired_was_brain_directive,
            expired_ttl_secs,
            expired_intent,
            reset_pair,
            slot: std::sync::Arc::clone(&s.perception_slot),
        })
    }

    pub(crate) async fn handle_directive_expired(
        &self,
        body_id: &str,
        revision: u64,
        notify_brain: bool,
    ) {
        let body_spec = self.bodies.get_spec(body_id);
        let handshake = self.bodies.handshake(body_id);
        let default_intent = handshake.as_ref().and_then(|h| h.default_activity.clone());
        let can_resolve_cerebellum =
            body_spec
                .as_ref()
                .zip(handshake.as_ref())
                .is_some_and(|(spec, hs)| {
                    !spec.cerebellum_disabled
                        && self
                            .cerebellums
                            .resolve_for_session(spec, hs)
                            .ok()
                            .flatten()
                            .is_some()
                });

        let Some(tx) = self.transition_expired_directive(
            body_id,
            revision,
            default_intent.as_deref(),
            can_resolve_cerebellum,
        ) else {
            return;
        };

        if tx.resumed_default {
            self.clear_work_if_current(body_id, tx.rev).await;
            if let Err(err) = self.publish_projection_context(body_id).await {
                warn!(body_id, error = %err, "failed to publish default activity");
            }
            tx.slot.wake();
            self.emit_session_changed(body_id, EmbodiedSessionChangeKind::DirectiveUpdated)
                .await;
            if notify_brain && tx.expired_was_brain_directive {
                let stage_note =
                    format_stage_expiry_reason(tx.expired_ttl_secs, tx.expired_intent.as_deref());
                self.dispatch_escalation(
                    body_id,
                    EscalationDecision {
                        code: "directive_expired".to_owned(),
                        urgency: EscalationUrgency::Normal,
                        halt_cerebellum: false,
                        reason: stage_note,
                        frame_id: None,
                        frame: None,
                    },
                    EmbodiedEmergencySource::Escalation,
                )
                .await;
            }
            return;
        }

        self.send_stop_and_clear_work(
            body_id,
            BodyControlCommand {
                mode: BodyControlMode::SoftPause,
                directive_revision: tx.rev,
                reason: "directive ttl expired".to_owned(),
            },
            tx.reset_pair,
        )
        .await;
        self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Stopped)
            .await;
        if notify_brain {
            self.dispatch_escalation(
                body_id,
                EscalationDecision {
                    code: "directive_expired".to_owned(),
                    urgency: EscalationUrgency::Normal,
                    halt_cerebellum: false,
                    reason: "active directive TTL expired".to_owned(),
                    frame_id: None,
                    frame: None,
                },
                EmbodiedEmergencySource::Escalation,
            )
            .await;
        }
    }

    pub(crate) async fn dispatch_escalation(
        &self,
        body_id: &str,
        decision: EscalationDecision,
        emergency_source: EmbodiedEmergencySource,
    ) {
        if let Some(admitted) = self.admit_escalation(body_id, decision, emergency_source) {
            self.deliver_escalation(body_id, admitted).await;
        }
    }

    pub(super) fn admit_escalation(
        &self,
        body_id: &str,
        decision: EscalationDecision,
        emergency_source: EmbodiedEmergencySource,
    ) -> Option<AdmittedEscalation> {
        let req_unlock = self
            .bodies
            .get_spec(body_id)
            .zip(self.bodies.handshake(body_id))
            .is_some_and(|(spec, hs)| self.effective_require_safety_unlock(&spec, &hs));

        let (bound_bot, rev, summary_preview, halt_cmd, reset_pair, state_halted) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let s = sessions.get_mut(body_id)?;
            s.total_escalations = s.total_escalations.saturating_add(1);
            let mut halt_cmd = None;
            let mut reset_pair = None;
            let mut state_halted = false;
            if decision.halt_cerebellum {
                if decision.urgency == EscalationUrgency::Urgent {
                    let new_rev = s.halt_actuation(
                        SessionState::EmergencyHold,
                        true,
                        true,
                        Some(format!("{}: {}", decision.code, decision.reason)),
                    );
                    if req_unlock {
                        s.operator_safety_locked = true;
                    }
                    halt_cmd = Some(BodyControlCommand {
                        mode: BodyControlMode::EmergencyHold,
                        directive_revision: new_rev,
                        reason: format!("escalation: {}", decision.code),
                    });
                    reset_pair = s
                        .active_cerebellum_id
                        .clone()
                        .map(|cid| (cid, s.remote_session_id.clone()));
                    state_halted = true;
                } else if s.state == SessionState::CerebellumActive
                    || (s.state == SessionState::BrainToolActive && s.directive.is_some())
                {
                    // Revoke the suspended directive too. A running tool keeps its
                    // lease until it unwinds; a yielded turn has no actuator left.
                    let next_state = s.idle_or_locked_state();
                    let new_rev = s.halt_actuation(next_state, false, true, None);
                    halt_cmd = Some(BodyControlCommand {
                        mode: BodyControlMode::SoftPause,
                        directive_revision: new_rev,
                        reason: format!("escalation: {}", decision.code),
                    });
                    reset_pair = s
                        .active_cerebellum_id
                        .clone()
                        .map(|cid| (cid, s.remote_session_id.clone()));
                    state_halted = true;
                } else {
                    s.cancel_in_flight_step();
                    let new_rev = s.directive_revision;
                    halt_cmd = Some(BodyControlCommand {
                        mode: BodyControlMode::SoftPause,
                        directive_revision: new_rev,
                        reason: format!("escalation: {}", decision.code),
                    });
                }
            }
            (
                s.bound_bot_id.clone(),
                s.directive_revision,
                s.last_summary_preview.clone(),
                halt_cmd,
                reset_pair,
                state_halted,
            )
        };

        Some(AdmittedEscalation {
            decision,
            emergency_source,
            bound_bot,
            revision: rev,
            summary_preview,
            halt_cmd,
            reset_pair,
            state_halted,
        })
    }

    async fn emit_escalation_signal(
        &self,
        body_id: &str,
        decision: &EscalationDecision,
        emergency_source: EmbodiedEmergencySource,
        bound_bot: Option<proto::BotId>,
        rev: u64,
    ) {
        let sanitized_reason = sanitize_untrusted_text(&decision.reason, 256);
        if decision.urgency == EscalationUrgency::Urgent {
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_EMERGENCY,
                &EmbodiedSessionEmergencySignal {
                    body_id: body_id.to_owned(),
                    source: emergency_source,
                    code: decision.code.clone(),
                    urgency: decision.urgency,
                    halt_cerebellum: decision.halt_cerebellum,
                    reason: sanitized_reason,
                    directive_revision: rev,
                    triggered_at_ms: self.now_ms(),
                },
            )
            .await;
        } else {
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_ESCALATED,
                &EmbodiedSessionEscalatedSignal {
                    body_id: body_id.to_owned(),
                    bound_bot_id: bound_bot,
                    code: decision.code.clone(),
                    urgency: decision.urgency,
                    halt_cerebellum: decision.halt_cerebellum,
                    reason: sanitized_reason,
                    directive_revision: rev,
                    escalated_at_ms: self.now_ms(),
                },
            )
            .await;
        }
    }

    pub(super) async fn deliver_escalation(&self, body_id: &str, escalation: AdmittedEscalation) {
        let AdmittedEscalation {
            decision,
            emergency_source,
            bound_bot,
            revision: rev,
            summary_preview,
            halt_cmd,
            reset_pair,
            state_halted,
        } = escalation;
        if let Some(cmd) = halt_cmd {
            self.send_stop_and_clear_work(body_id, cmd, reset_pair)
                .await;
            if state_halted && self.current_revision_and_state(body_id).0 == rev {
                self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Stopped)
                    .await;
            }
        }

        self.emit_escalation_signal(body_id, &decision, emergency_source, bound_bot.clone(), rev)
            .await;
        let Some(bot_id) = bound_bot else {
            return;
        };

        let mut text = format!(
            "[Body update]\nbody_id: {body_id}\ncode: {}\nurgency: {}\nmotion_paused: {}\n",
            decision.code, decision.urgency, decision.halt_cerebellum
        );
        let untrusted_detail = match summary_preview {
            Some(prev) => format!("reason: {}\nlatest_summary: {prev}", decision.reason),
            None => format!("reason: {}", decision.reason),
        };
        text.push_str(&wrap_untrusted_body_telemetry(
            body_id,
            &untrusted_detail,
            1_024,
        ));

        let mut parts = vec![Part::text(text)];
        if let Some(ref fref) = decision.frame {
            let cancel = CancelToken::new();
            match self
                .bodies
                .upload_media_ref_to_blob(body_id, fref, &cancel)
                .await
            {
                Ok((uploaded, _, _)) => parts.push(uploaded.part),
                Err(err) => {
                    warn!(body_id = %body_id, frame_id = %fref.frame_id, error = %err, "failed to upload inline event frame");
                }
            }
        } else if let Some(ref frame_id) = decision.frame_id {
            let cancel = CancelToken::new();
            if let Some(blob_part) = self
                .bodies
                .upload_frame_id_if_cached(body_id, frame_id, &cancel)
                .await
            {
                parts.push(blob_part);
            }
        }

        if let Err(err) = self
            .host
            .bot_talk(
                &bot_id,
                parts,
                decision.urgency.to_priority(),
                Some(super::new_notice_key()),
            )
            .await
        {
            warn!(body_id = %body_id, bot_id = %bot_id, error = %err, "bot.talk escalation dispatch failed");
        }
    }

    pub(crate) async fn halt_and_escalate_unavailable(&self, body_id: &str, err_detail: &str) {
        self.dispatch_escalation(
            body_id,
            EscalationDecision {
                code: "cerebellum_unavailable".to_owned(),
                urgency: EscalationUrgency::High,
                halt_cerebellum: true,
                reason: format!(
                    "autonomous motion control is temporarily unavailable; pause or act directly until recovered ({err_detail})"
                ),
                frame_id: None,
                frame: None,
            },
            EmbodiedEmergencySource::Escalation,
        )
        .await;
    }
}
