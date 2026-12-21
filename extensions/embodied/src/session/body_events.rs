// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Apply incoming events in wire order and defer only their external effects.

use std::sync::Arc;

use super::{SessionCoordinator, escalation_dispatch, takeover};
use crate::contract::{
    BodyEvent, EmbodiedEmergencySource, EmbodiedSafetyLockChangedSignal,
    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
};
use crate::host_port::emit_typed_signal;

/// The control transition is committed before the transport accepts the next frame.
/// Only these effects may wait behind a previous notification or acknowledgement.
pub(crate) enum BodyEventEffects {
    Escalation(Box<escalation_dispatch::AdmittedEscalation>),
    Takeover(takeover::TakeoverTransition),
    SafetyLock {
        clear_revision: Option<u64>,
        signal: EmbodiedSafetyLockChangedSignal,
    },
}

impl SessionCoordinator {
    /// Apply the current connection's control transition synchronously in wire order.
    pub(crate) fn admit_body_event(
        self: &Arc<Self>,
        body_id: &str,
        event: &BodyEvent,
    ) -> Option<BodyEventEffects> {
        match event {
            BodyEvent::Dialogue {
                batch_id,
                lines,
                pending,
            } => {
                self.handle_dialogue_event(body_id, batch_id, lines, *pending);
                return None;
            }
            BodyEvent::HumanTakeover { active, holder } => {
                let transition =
                    self.apply_human_takeover(body_id, *active, holder.as_deref(), None)?;
                return Some(BodyEventEffects::Takeover(transition));
            }
            BodyEvent::SafetyLockChanged { locked, reason } => {
                let (revision, signal) =
                    self.apply_safety_lock_changed(body_id, *locked, reason)?;
                return Some(BodyEventEffects::SafetyLock {
                    clear_revision: locked.then_some(revision),
                    signal,
                });
            }
            BodyEvent::Emergency { .. }
            | BodyEvent::Alert { .. }
            | BodyEvent::ExecutionStuck { .. } => {}
        }

        let decision = {
            let cooldown_secs = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .escalation_cooldown_secs;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut(body_id).and_then(|s| {
                s.escalation_gate
                    .evaluate_body_event(event, cooldown_secs, now_ms)
            })
        };
        let source = if matches!(event, BodyEvent::Emergency { .. }) {
            EmbodiedEmergencySource::Body
        } else {
            EmbodiedEmergencySource::Escalation
        };
        let admitted = self.admit_escalation(body_id, decision?, source)?;
        Some(BodyEventEffects::Escalation(Box::new(admitted)))
    }

    pub(crate) async fn deliver_body_event(&self, body_id: &str, effects: BodyEventEffects) {
        match effects {
            BodyEventEffects::Escalation(escalation) => {
                self.deliver_escalation(body_id, *escalation).await;
            }
            BodyEventEffects::Takeover(transition) => {
                self.deliver_takeover(body_id, transition).await;
            }
            BodyEventEffects::SafetyLock {
                clear_revision,
                signal,
            } => {
                if let Some(revision) = clear_revision {
                    self.clear_work_if_current(body_id, revision).await;
                }
                emit_typed_signal(
                    &*self.host,
                    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
                    &signal,
                )
                .await;
            }
        }
    }
}
