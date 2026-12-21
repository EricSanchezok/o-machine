// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validate a proposed directive, publish its context and track expiry for the current revision.

use std::sync::Arc;
use std::time::Duration;

use proto::capability::InvocationChannel;
use proto::event::Part;
use proto::{BotId, CapabilityOutput, Value};
use sdk::CancelToken;
use tracing::warn;

use super::SessionCoordinator;
use super::dialogue::format_dialogue_interrupt;
use super::state::{BodySession, BrainCallGuard};
use crate::contract::{
    ActionMode, BodyHandshake, Directive, EmbodiedError, EmbodiedSessionChangeKind, Result,
    SessionSnapshot, SessionState, SetDirectiveToolArgs,
};

/// Outcome of `set_directive`: either applied normally or intercepted pre-commit by newer
/// relevant dialogue / pending dialogue tail.
pub(crate) enum DirectiveOutcome {
    Applied(Box<SessionSnapshot>),
    Interrupted(CapabilityOutput),
}

/// Only the assignment is reversible. Physical tool ownership, safety and transport
/// state may change independently while the Body receives the projection.
struct PreviousAssignment {
    revision: u64,
    directive: Option<Directive>,
    is_default_activity: bool,
    hold_reason: Option<String>,
    cerebellum_id: Option<String>,
    replacement_cerebellum_id: Option<String>,
    turn_reservation_since_ms: Option<i64>,
}

impl BodySession {
    fn check_directive_admission(&self, body_id: &str, bot_id: &BotId) -> Result<()> {
        if self.bound_bot_id.as_ref() != Some(bot_id) {
            return Err(EmbodiedError::Unauthorized(format!(
                "bot '{bot_id}' does not own lease on body '{body_id}'"
            )));
        }
        if self.state == SessionState::SafetyLocked || self.is_safety_locked() {
            return Err(EmbodiedError::SafetyLocked(format!(
                "body '{body_id}' is safety-locked; report the lock and wait for clearance before starting motion"
            )));
        }
        if matches!(
            self.state,
            SessionState::PausedByHuman | SessionState::EmergencyHold
        ) {
            return Err(EmbodiedError::Conflict(format!(
                "body '{body_id}' is in state '{}' and cannot accept a new directive until cleared",
                self.state
            )));
        }
        Ok(())
    }

    fn replace_assignment(
        &mut self,
        directive: Directive,
        cerebellum_id: Option<String>,
    ) -> PreviousAssignment {
        let revision = directive.directive_revision;
        let previous = PreviousAssignment {
            revision: self.directive_revision,
            directive: self.directive.replace(directive),
            is_default_activity: self.is_default_activity,
            hold_reason: self.hold_reason.take(),
            cerebellum_id: std::mem::replace(&mut self.active_cerebellum_id, cerebellum_id),
            replacement_cerebellum_id: self.active_cerebellum_id.clone(),
            turn_reservation_since_ms: self.turn_reservation_since_ms.take(),
        };
        self.cancel_in_flight_step();
        self.directive_revision = revision;
        self.is_default_activity = false;
        self.axis_commits.clear();
        self.steady_state.reset();
        self.escalation_gate.reset_for_new_directive();
        self.state = self.assigned_state();
        previous
    }

    fn restore_assignment(&mut self, previous: PreviousAssignment) {
        self.directive_revision = previous.revision;
        self.directive = previous.directive;
        self.is_default_activity = previous.is_default_activity;
        self.hold_reason = previous.hold_reason;
        if self.active_cerebellum_id == previous.replacement_cerebellum_id {
            self.active_cerebellum_id = previous.cerebellum_id;
            self.turn_reservation_since_ms = previous.turn_reservation_since_ms;
        }
        self.state = self.assigned_state();
    }
}

fn validate_directive_params(
    body_id: &str,
    handshake: &BodyHandshake,
    args: &SetDirectiveToolArgs,
) -> Result<()> {
    if let Some(ref schema) = handshake.directive_params_schema {
        let validator = jsonschema::validator_for(schema).map_err(|err| {
            EmbodiedError::InvalidArgument(format!(
                "body '{body_id}' declared invalid directive_params_schema: {err}"
            ))
        })?;
        let params_val = Value::Object(args.params.clone());
        if let Err(err) = validator.validate(&params_val) {
            let path = err.instance_path().to_string();
            let loc = if path.is_empty() {
                "params".to_owned()
            } else {
                format!("params{path}")
            };
            let valid_keys = schema
                .get("properties")
                .and_then(Value::as_object)
                .map(|props| {
                    props
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let hint = if valid_keys.is_empty() {
                String::new()
            } else {
                format!(" Valid top-level params keys: {valid_keys}.")
            };
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid {loc} for body '{body_id}': {err}.{hint}"
            )));
        }
    }

    Ok(())
}

impl SessionCoordinator {
    /// Check the Body contract and resolve its current binding before locking the session.
    fn resolve_directive_cerebellum(
        &self,
        body_id: &str,
        args: &SetDirectiveToolArgs,
    ) -> Result<Option<String>> {
        let body_spec = self
            .bodies
            .get_spec(body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;
        if !self.bodies.is_online(body_id) {
            return Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline"
            )));
        }
        let handshake = self.bodies.handshake(body_id).ok_or_else(|| {
            EmbodiedError::TemporarilyUnavailable(format!("body '{body_id}' handshake unavailable"))
        })?;

        validate_directive_params(body_id, &handshake, args)?;

        Ok(self
            .cerebellums
            .resolve_for_session(&body_spec, &handshake)?
            .map(|resolved| resolved.spec.id))
    }

    /// Publishes or atomically updates a `Directive` card, validating `params` against the Body's
    /// optional `directive_params_schema`, gating on newer relevant dialogue / pending tail,
    /// incrementing `directive_revision`, and starting the S1 loop.
    pub(crate) async fn set_directive(
        self: &Arc<Self>,
        bot_id: &BotId,
        args: SetDirectiveToolArgs,
        label_body_id: Option<&str>,
        invocation_channel: InvocationChannel,
    ) -> Result<DirectiveOutcome> {
        if args.intent.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "set_directive requires non-empty 'intent'".to_owned(),
            ));
        }
        let body_id =
            self.resolve_target_body(Some(bot_id), args.body_id.as_deref(), label_body_id)?;
        let cerebellum_id = self.resolve_directive_cerebellum(&body_id, &args)?;
        let now_ms = self.now_ms();
        let ttl_secs = args.ttl_secs;
        let expires_at_ms = ttl_secs.map(|ttl| {
            now_ms.saturating_add(i64::try_from(ttl.saturating_mul(1_000)).unwrap_or(i64::MAX))
        });

        let (_call_guard, next_revision, reset_old, slot, previous) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(&body_id).ok_or_else(|| {
                EmbodiedError::Conflict(format!("body '{body_id}' is not attached"))
            })?;

            session.check_directive_admission(&body_id, bot_id)?;
            let entered_step_seq = (invocation_channel == InvocationChannel::DirectTool)
                .then(|| session.dialogue.begin_brain_call());
            if let Some(step_seen_seq) = entered_step_seq
                && let Some(interrupt) = session.dialogue.check_gate(step_seen_seq, now_ms)
            {
                let text = format_dialogue_interrupt(&body_id, "Directive", &interrupt);
                session.dialogue.end_brain_call();
                return Ok(DirectiveOutcome::Interrupted(CapabilityOutput::error(
                    vec![Part::text(text)],
                )));
            }

            let next_revision = session.directive_revision.saturating_add(1);
            let directive = Directive {
                directive_revision: next_revision,
                intent: args.intent.trim().to_owned(),
                rules: args.rules,
                params: args.params,
                ttl_secs: args.ttl_secs,
                created_at_ms: now_ms,
                expires_at_ms,
            };

            let previous = session.replace_assignment(directive, cerebellum_id);
            let reset_old = previous
                .cerebellum_id
                .as_ref()
                .filter(|id| Some(*id) != session.active_cerebellum_id.as_ref())
                .map(|id| (id.clone(), session.remote_session_id.clone()));
            let call_guard = entered_step_seq
                .map(|seq| BrainCallGuard::from_entered(&self.sessions, &body_id, seq));
            (
                call_guard,
                next_revision,
                reset_old,
                Arc::clone(&session.perception_slot),
                previous,
            )
        };

        // Send projection context before persisting active work; roll back on transport failure.
        if let Err(err) = self.publish_projection_context(&body_id).await {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = sessions.get_mut(&body_id)
                && session.directive_revision == next_revision
                && session.bound_bot_id.as_ref() == Some(bot_id)
            {
                session.restore_assignment(previous);
            }
            return Err(err);
        }

        self.arm_directive_timer(&body_id, next_revision, ttl_secs);

        if let Err(error) = self.persist_active_work(&body_id, next_revision).await {
            warn!(%body_id, %error, "could not persist active work record");
        }
        if let Some((previous_cerebellum_id, remote_session_id)) = reset_old {
            self.cerebellums
                .reset_session(&previous_cerebellum_id, &remote_session_id)
                .await;
        }
        slot.wake();
        self.emit_session_changed(&body_id, EmbodiedSessionChangeKind::DirectiveUpdated)
            .await;
        Ok(DirectiveOutcome::Applied(Box::new(
            self.snapshot_for_body(&body_id),
        )))
    }

    /// Arms (or clears) a cancellable per-directive TTL timer so stage directives expire
    /// deterministically even during perception silence or Brain-only mode (`cerebellum = none`).
    fn arm_directive_timer(
        self: &Arc<Self>,
        body_id: &str,
        expected_revision: u64,
        ttl_secs: Option<u64>,
    ) {
        let timer_cancel = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(body_id) else {
                return;
            };
            if session.directive_revision != expected_revision {
                return;
            }
            session.cancel_directive_timer();
            let Some(secs) = ttl_secs else {
                return;
            };
            let cancel = CancelToken::new();
            session.directive_timer_cancel = Some(cancel.clone());
            (cancel, secs)
        };

        let (cancel, secs) = timer_cancel;
        let coordinator = Arc::clone(self);
        let body_id_owned = body_id.to_owned();
        // Clamp sleep duration to 1 year so extreme `ttl_secs` never overflows Tokio's timer wheel.
        let sleep_dur = Duration::from_secs(secs.min(86_400 * 365));
        tokio::spawn(async move {
            if cancel
                .run_until_cancelled(tokio::time::sleep(sleep_dur))
                .await
                .is_none()
            {
                return;
            }
            let notify_brain =
                coordinator.should_notify_directive_expiry(&body_id_owned, expected_revision);
            coordinator
                .handle_directive_expired(&body_id_owned, expected_revision, notify_brain)
                .await;
        });
    }

    fn should_notify_directive_expiry(&self, body_id: &str, expected_revision: u64) -> bool {
        let last_empty = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(s) = sessions.get(body_id) else {
                return false;
            };
            if s.directive_revision != expected_revision {
                return false;
            }
            s.last_perception_at_ms.is_some() && s.last_perception_options_empty
        };
        if !last_empty {
            return true;
        }
        let Some(body_spec) = self.bodies.get_spec(body_id) else {
            return true;
        };
        let Some(handshake) = self.bodies.handshake(body_id) else {
            return true;
        };
        let is_discrete = handshake.supported_action_modes == [ActionMode::DiscreteChoice]
            || self
                .cerebellums
                .resolve_for_session(&body_spec, &handshake)
                .ok()
                .flatten()
                .is_some_and(|r| r.action_mode == ActionMode::DiscreteChoice);
        !is_discrete
    }
}
