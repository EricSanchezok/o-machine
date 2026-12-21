// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Safety lock, human takeover, operator emergency stop, and realtime floor-control arbitration.
//!
//! Security invariants:
//! 1. `operator_safety_locked` and `body_safety_locked` are tracked separately; an untrusted
//!    `BodyEvent::SafetyLockChanged { locked: false }` can only clear `body_safety_locked`.
//! 2. `operator_emergency_stop` can only be cleared by operator `unlock_body` (or detach), never
//!    by a Body `HumanTakeover { active: false }` or realtime floor signal.
//! 3. `confirm_control` never corrupts `Detached` sessions into `SafetyLocked`.

use proto::event::Part;
use proto::{BotId, Value};
use tracing::warn;

use crate::contract::{
    BodyControlCommand, BodyControlMode, EmbodiedEmergencySource, EmbodiedError,
    EmbodiedSafetyLockChangedSignal, EmbodiedSessionChangeKind, EmbodiedSessionEmergencySignal,
    EscalationUrgency, Result, SIGNAL_SUFFIX_SESSION_EMERGENCY,
    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED, SessionSnapshot, SessionState,
    sanitize_untrusted_text, validate_identifier,
};
use crate::host_port::emit_typed_signal;
use crate::session::SessionCoordinator;
use crate::session::state::BodySession;

pub(crate) struct TakeoverTransition {
    command: BodyControlCommand,
    bound_bot: Option<BotId>,
    state: SessionState,
}

fn apply_human_takeover_activate(
    session: &mut BodySession,
    holder: Option<&str>,
    realtime_origin: Option<(&str, Option<u64>)>,
) -> Option<TakeoverTransition> {
    if matches!(
        session.state,
        SessionState::EmergencyHold | SessionState::Detached
    ) {
        return None;
    }
    let reason = format!("human takeover by {}", holder.unwrap_or("operator"));
    if session.state == SessionState::PausedByHuman {
        match realtime_origin {
            None => {
                // Hardware takeover takes authoritative precedence over a realtime floor pause so
                // a subsequent realtime release cannot clear it.
                session.human_takeover_realtime_session_id = None;
                session.human_takeover_floor_epoch = None;
                if !session.operator_emergency_stop {
                    session.hold_reason = Some(reason);
                }
            }
            Some((rt_sid, epoch)) => {
                if session.operator_emergency_stop {
                    return None;
                }
                let cur_rt_sid = session.human_takeover_realtime_session_id.as_deref()?;
                if let (Some(sig_ep), Some(cur_ep)) = (epoch, session.human_takeover_floor_epoch)
                    && cur_rt_sid == rt_sid
                    && sig_ep < cur_ep
                {
                    return None;
                }
                session.human_takeover_realtime_session_id = Some(rt_sid.to_owned());
                session.human_takeover_floor_epoch = epoch;
                session.hold_reason = Some(reason);
            }
        }
        // Refresh ownership metadata without replaying the same transition.
        return None;
    }

    let rev = session.halt_actuation(
        SessionState::PausedByHuman,
        true,
        false,
        Some(reason.clone()),
    );
    if let Some((rt_sid, epoch)) = realtime_origin {
        session.human_takeover_realtime_session_id = Some(rt_sid.to_owned());
        session.human_takeover_floor_epoch = epoch;
    }
    let cmd = BodyControlCommand {
        mode: BodyControlMode::Manual,
        directive_revision: rev,
        reason,
    };
    Some(TakeoverTransition {
        command: cmd,
        bound_bot: session.bound_bot_id.clone(),
        state: session.state,
    })
}

fn apply_human_takeover_release(
    session: &mut BodySession,
    req_unlock: bool,
    realtime_origin: Option<(&str, Option<u64>)>,
) -> Option<TakeoverTransition> {
    if session.state != SessionState::PausedByHuman {
        return None;
    }
    // An operator emergency stop may only be released via explicit operator `unlock_body`.
    if session.operator_emergency_stop {
        return None;
    }
    if let Some((rt_sid, sig_epoch)) = realtime_origin {
        if session.human_takeover_realtime_session_id.as_deref() != Some(rt_sid) {
            return None;
        }
        if let (Some(sig_ep), Some(cur_ep)) = (sig_epoch, session.human_takeover_floor_epoch)
            && sig_ep < cur_ep
        {
            return None;
        }
    }
    if req_unlock {
        session.operator_safety_locked = true;
    }
    session.hold_reason = None;
    session.human_takeover_realtime_session_id = None;
    session.human_takeover_floor_epoch = None;
    session.state = if session.bound_bot_id.is_none() {
        SessionState::Detached
    } else {
        session.idle_or_locked_state()
    };
    session.directive_revision = session.directive_revision.saturating_add(1);
    let command = BodyControlCommand {
        mode: if session.is_safety_locked() {
            BodyControlMode::SafetyLock
        } else {
            BodyControlMode::Release
        },
        directive_revision: session.directive_revision,
        reason: "Manual control released".to_owned(),
    };
    Some(TakeoverTransition {
        command,
        bound_bot: session.bound_bot_id.clone(),
        state: session.state,
    })
}

impl SessionCoordinator {
    /// Applies a `body.control_ack` from the Body. Updates `control_revision` monotonically and
    /// only engages `body_safety_locked` when an attached, unlocked session unexpectedly reports
    /// `held: true` on the active revision.
    pub(crate) fn confirm_control(
        &self,
        body_id: &str,
        directive_revision: u64,
        control_revision: u64,
        mode: BodyControlMode,
        held: bool,
    ) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(body_id) {
            if control_revision < session.control_revision {
                return;
            }
            session.control_revision = control_revision;
            session.control_ack_tx.send_modify(|progress| {
                progress.acknowledged_revision =
                    progress.acknowledged_revision.max(directive_revision);
            });
            if held
                && mode != BodyControlMode::SoftPause
                && directive_revision == session.directive_revision
                && session.bound_bot_id.is_some()
                && !matches!(
                    session.state,
                    SessionState::Detached
                        | SessionState::PausedByHuman
                        | SessionState::EmergencyHold
                        | SessionState::SafetyLocked
                )
            {
                session.body_safety_locked = true;
                session.halt_actuation(
                    SessionState::SafetyLocked,
                    true,
                    true,
                    Some("Local interlock active".into()),
                );
            }
        }
    }

    /// Handles a Body-reported `SafetyLockChanged` event without ever allowing an untrusted Body
    /// to clear an operator-imposed safety lock.
    pub(super) fn apply_safety_lock_changed(
        &self,
        body_id: &str,
        locked: bool,
        reason: &str,
    ) -> Option<(u64, EmbodiedSafetyLockChangedSignal)> {
        let (revision, effective_locked, state) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(body_id)?;
            session.body_safety_locked = locked;
            if locked {
                let next_state = if session.bound_bot_id.is_some() {
                    SessionState::SafetyLocked
                } else {
                    session.state
                };
                session.halt_actuation(next_state, true, true, Some(reason.to_owned()));
            } else if session.operator_safety_locked {
                warn!(
                    %body_id,
                    "Body reported local safety unlock, but operator safety lock remains active"
                );
            } else if session.state == SessionState::SafetyLocked {
                session.state = if session.bound_bot_id.is_some() {
                    SessionState::ReadyIdle
                } else {
                    SessionState::Detached
                };
                session.hold_reason = None;
            }
            (
                session.directive_revision,
                session.is_safety_locked(),
                session.state,
            )
        };
        Some((
            revision,
            EmbodiedSafetyLockChangedSignal {
                body_id: body_id.to_owned(),
                locked: effective_locked,
                state,
                reason: sanitize_untrusted_text(reason, 256),
                changed_at_ms: self.now_ms(),
            },
        ))
    }

    /// Operator explicit safety unlock (`SafetyLocked` / `EmergencyHold` / `PausedByHuman` -> `ReadyIdle`).
    pub(crate) async fn unlock_body(
        &self,
        body_id: &str,
        reason: Option<String>,
    ) -> Result<SessionSnapshot> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let reason_str = reason.unwrap_or_else(|| "operator explicit unlock".to_owned());
        {
            let cap = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_ring_capacity;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .entry(body_id.to_owned())
                .or_insert_with(|| BodySession::new(body_id, cap, now_ms));
            session.directive_revision = session.directive_revision.saturating_add(1);
            session.operator_safety_locked = false;
            session.body_safety_locked = false;
            session.operator_emergency_stop = false;
            session.hold_reason = None;
            session.human_takeover_realtime_session_id = None;
            session.human_takeover_floor_epoch = None;
            if matches!(
                session.state,
                SessionState::SafetyLocked
                    | SessionState::EmergencyHold
                    | SessionState::PausedByHuman
            ) {
                session.state = if session.bound_bot_id.is_some() {
                    SessionState::ReadyIdle
                } else {
                    SessionState::Detached
                };
            }
        }
        let snap = self.snapshot_for_body(body_id);
        if let Some(handle) = self.bodies.connection_handle(body_id) {
            handle
                .control(BodyControlCommand {
                    mode: BodyControlMode::Release,
                    directive_revision: snap.directive_revision,
                    reason: reason_str.clone(),
                })
                .await?;
        }
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
            &EmbodiedSafetyLockChangedSignal {
                body_id: body_id.to_owned(),
                locked: false,
                state: snap.state,
                reason: sanitize_untrusted_text(&reason_str, 256),
                changed_at_ms: self.now_ms(),
            },
        )
        .await;
        Ok(snap)
    }

    /// Operator explicit safety lock (`-> SafetyLocked` + `body.control(SafetyLock)`).
    pub(crate) async fn lock_body(
        &self,
        body_id: &str,
        reason: Option<String>,
    ) -> Result<SessionSnapshot> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let reason_str = reason.unwrap_or_else(|| "operator explicit lock".to_owned());
        let rev = {
            let cap = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_ring_capacity;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .entry(body_id.to_owned())
                .or_insert_with(|| BodySession::new(body_id, cap, now_ms));
            session.operator_safety_locked = true;
            let next_state = if session.bound_bot_id.is_some() {
                SessionState::SafetyLocked
            } else {
                session.state
            };
            session.halt_actuation(next_state, true, true, Some(reason_str.clone()))
        };
        self.send_stop_and_clear_work(
            body_id,
            BodyControlCommand {
                mode: BodyControlMode::SafetyLock,
                directive_revision: rev,
                reason: reason_str.clone(),
            },
            None,
        )
        .await;
        let snap = self.snapshot_for_body(body_id);
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
            &EmbodiedSafetyLockChangedSignal {
                body_id: body_id.to_owned(),
                locked: true,
                state: snap.state,
                reason: sanitize_untrusted_text(&reason_str, 256),
                changed_at_ms: self.now_ms(),
            },
        )
        .await;
        Ok(snap)
    }

    /// Operator kill-switch (`PausedByHuman` + `operator_emergency_stop = true` +
    /// `body.control(EmergencyHold)` + cancel in-flight S1/S2).
    pub(crate) async fn operator_emergency_stop(
        &self,
        target_body_id: Option<&str>,
        reason: Option<String>,
    ) -> Result<Vec<String>> {
        let targets: Vec<String> = if let Some(id) = target_body_id {
            validate_identifier(id, "body")?;
            if self.bodies.get_spec(id).is_none() {
                return Err(EmbodiedError::NotFound(format!("unknown body '{id}'")));
            }
            vec![id.to_owned()]
        } else {
            self.bodies.list_specs().into_iter().map(|s| s.id).collect()
        };

        let reason_str = reason.unwrap_or_else(|| "operator emergency stop".to_owned());
        let mut stopped = Vec::new();
        for body_id in targets {
            let (rev, bound_bot) = {
                let cap = self
                    .runtime_config
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .trace_ring_capacity;
                let now_ms = self.now_ms();
                let mut sessions = self
                    .sessions
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let session = sessions
                    .entry(body_id.clone())
                    .or_insert_with(|| BodySession::new(&body_id, cap, now_ms));
                let rev = session.halt_actuation(
                    SessionState::PausedByHuman,
                    true,
                    true,
                    Some(reason_str.clone()),
                );
                session.operator_emergency_stop = true;
                if let (Some(spec), Some(hs)) = (
                    self.bodies.get_spec(&body_id),
                    self.bodies.handshake(&body_id),
                ) && self.effective_require_safety_unlock(&spec, &hs)
                {
                    session.operator_safety_locked = true;
                }
                (rev, session.bound_bot_id.clone())
            };

            self.send_stop_and_clear_work(
                &body_id,
                BodyControlCommand {
                    mode: BodyControlMode::EmergencyHold,
                    directive_revision: rev,
                    reason: reason_str.clone(),
                },
                None,
            )
            .await;
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_EMERGENCY,
                &EmbodiedSessionEmergencySignal {
                    body_id: body_id.clone(),
                    source: EmbodiedEmergencySource::Operator,
                    code: "operator_emergency_stop".to_owned(),
                    urgency: EscalationUrgency::Urgent,
                    halt_cerebellum: true,
                    reason: sanitize_untrusted_text(&reason_str, 256),
                    directive_revision: rev,
                    triggered_at_ms: self.now_ms(),
                },
            )
            .await;
            if let Some(bot_id) = bound_bot {
                let msg = format!(
                    "[Operator emergency stop]\nbody_id: {body_id}\nstate: paused_by_human\nreason: {}",
                    sanitize_untrusted_text(&reason_str, 256)
                );
                let _ = self
                    .host
                    .bot_talk(
                        &bot_id,
                        vec![Part::text(msg)],
                        EscalationUrgency::Urgent.to_priority(),
                        Some(super::new_notice_key()),
                    )
                    .await;
            }
            stopped.push(body_id);
        }
        Ok(stopped)
    }

    pub(super) fn apply_human_takeover(
        &self,
        body_id: &str,
        active: bool,
        holder: Option<&str>,
        realtime_origin: Option<(&str, Option<u64>)>,
    ) -> Option<TakeoverTransition> {
        let req_unlock = self
            .bodies
            .get_spec(body_id)
            .zip(self.bodies.handshake(body_id))
            .is_some_and(|(s, h)| self.effective_require_safety_unlock(&s, &h));

        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut(body_id).and_then(|session| {
                if active {
                    apply_human_takeover_activate(session, holder, realtime_origin)
                } else {
                    apply_human_takeover_release(session, req_unlock, realtime_origin)
                }
            })
        }
    }

    pub(super) async fn deliver_takeover(&self, body_id: &str, transition: TakeoverTransition) {
        let TakeoverTransition {
            command,
            bound_bot,
            state: new_state,
        } = transition;
        let active = command.mode == BodyControlMode::Manual;
        let revision = command.directive_revision;
        self.send_stop_and_clear_work(body_id, command, None).await;
        if self.current_revision_and_state(body_id).0 == revision {
            let change = if active {
                EmbodiedSessionChangeKind::HumanTakeover
            } else {
                EmbodiedSessionChangeKind::HumanReleased
            };
            self.emit_session_changed(body_id, change).await;
        }
        if let Some(bot_id) = bound_bot {
            let msg = format!(
                "[Human control update]\nbody_id: {body_id}\nhuman_takeover: {active}\nstate: {new_state}"
            );
            let _ = self
                .host
                .bot_talk(
                    &bot_id,
                    vec![Part::text(msg)],
                    if active {
                        EscalationUrgency::Urgent.to_priority()
                    } else {
                        EscalationUrgency::Normal.to_priority()
                    },
                    None,
                )
                .await;
        }
    }

    /// Consumes sibling `om-ext-realtime` Floor Control and room lifecycle signals
    /// (`realtime.floor.changed` and `realtime.session.closed`) to yield or return control cleanly
    /// (`PausedByHuman`).
    pub(crate) async fn on_realtime_floor_signal(&self, name: &str, payload: &Value) {
        let Some(rt_session_id) = payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        let (active, holder, floor_epoch) = match name {
            "realtime.floor.changed" => {
                let Some(floor) = payload.get("floor") else {
                    return;
                };
                let Some(state) = floor.get("state").and_then(Value::as_str) else {
                    return;
                };
                let epoch = floor.get("lease_epoch").and_then(Value::as_u64);
                match state {
                    "human_owned" => {
                        let holder = floor
                            .get("holder_participant_identity")
                            .or_else(|| floor.get("holder_source_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        (true, holder, epoch)
                    }
                    "agent_owned" | "released" => (false, None, epoch),
                    _ => return,
                }
            }
            "realtime.session.closed" => (false, None, None),
            _ => return,
        };

        let body_ids = self.resolve_realtime_target_bodies(payload);
        for body_id in body_ids {
            if let Some(transition) = self.apply_human_takeover(
                &body_id,
                active,
                holder.as_deref(),
                Some((rt_session_id, floor_epoch)),
            ) {
                self.deliver_takeover(&body_id, transition).await;
            }
        }
    }

    fn resolve_realtime_target_bodies(&self, payload: &Value) -> Vec<String> {
        let kind = payload.get("kind").and_then(Value::as_str);
        if kind != Some("robot") {
            return Vec::new();
        }

        if let Some(id) = payload
            .get("metadata")
            .and_then(|meta| meta.get("body_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return vec![id.to_owned()];
        }

        if let Some(rk) = payload
            .get("resource_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(id) = rk
                .strip_prefix("body:")
                .or_else(|| rk.strip_prefix("robot:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return vec![id.to_owned()];
            }
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sessions.contains_key(rk) {
                return vec![rk.to_owned()];
            }
        }

        Vec::new()
    }
}
