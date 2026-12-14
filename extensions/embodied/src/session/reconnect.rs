// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reconnect, disconnect, superseding-connection cleanup, hold reassertion, projection-context
//! publication, and interrupted-work recovery.

use proto::event::Part;
use tracing::warn;

use crate::contract::{
    BodyControlCommand, BodyControlMode, BodyOutboundEnvelope, BodyProjectionContext,
    EmbodiedError, EmbodiedSessionChangeKind, Result, STATE_PREFIX_WORK, SessionState,
    sanitize_untrusted_text,
};
use crate::session::SessionCoordinator;
use crate::session::state::SavedWorkRecord;

impl SessionCoordinator {
    /// Synchronously ensures a `BodySession` exists on connect and, if superseding a prior live
    /// connection, resets per-connection revisions and clears the perception slot immediately so
    /// the very first perception frame from the new connection is accepted cleanly.
    pub(crate) fn begin_connected_session(
        &self,
        body_id: &str,
        superseded: bool,
    ) -> Option<(String, String)> {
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
        let entry = sessions
            .entry(body_id.to_owned())
            .or_insert_with(|| crate::session::state::BodySession::new(body_id, cap, now_ms));
        if superseded {
            let (reset_info, slot) = entry.reset_connection_state();
            slot.clear_stale();
            reset_info
        } else {
            None
        }
    }

    /// Synchronously resets per-connection state and clears the perception slot on disconnect.
    pub(crate) fn begin_disconnected_session(
        &self,
        body_id: &str,
    ) -> (bool, Option<(String, String)>) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(body_id) {
            let (reset, slot) = session.reset_connection_state();
            slot.clear_stale();
            (true, reset)
        } else {
            (false, None)
        }
    }

    /// Runs the async cleanup tail for a disconnect or superseding reconnect off the global
    /// `event_rx` loop.
    pub(crate) async fn finish_connection_reset_io(
        &self,
        body_id: &str,
        reset_info: Option<(String, String)>,
        emit_disconnected_signal: bool,
    ) {
        self.clear_execute_acks_for_body(body_id).await;
        self.stop_dialogue_worker(body_id).await;
        if let Some((cid, sid)) = reset_info {
            self.cerebellums.reset_session(&cid, &sid).await;
        }
        if emit_disconnected_signal {
            self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Disconnected)
                .await;
        }
    }

    // Only the former owner may be notified. A stored intent never restores an
    // actuator lease, a target reference, a command, or a previous permission.
    pub(super) async fn persist_active_work(&self, body_id: &str) -> Result<()> {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        let record = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get(body_id).and_then(|session| {
                if session.is_safety_locked()
                    || session.is_default_activity
                    || !matches!(
                        session.state,
                        SessionState::CerebellumActive
                            | SessionState::BrainToolActive
                            | SessionState::ReadyIdle
                    )
                {
                    return None;
                }
                let owner = session.bound_bot_id.clone()?;
                let directive = session.directive.clone()?;
                Some(SavedWorkRecord { owner, directive })
            })
        };
        if let Some(record) = record {
            let payload = serde_json::to_value(&record).map_err(|err| {
                EmbodiedError::Internal(format!("failed to serialize saved work record: {err}"))
            })?;
            self.host.state_set(&key, payload).await
        } else {
            self.host.state_delete(&key).await
        }
    }

    pub(super) async fn clear_saved_work(&self, body_id: &str) {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        if let Err(error) = self.host.state_delete(&key).await {
            warn!(%body_id, %error, "could not clear saved work record");
        }
    }

    pub(crate) async fn notify_interrupted_work(&self, body_id: &str) -> Result<()> {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        let Some(raw) = self.host.state_get(&key).await? else {
            return Ok(());
        };
        let Ok(record) = serde_json::from_value::<SavedWorkRecord>(raw) else {
            warn!(%body_id, "deleting corrupt saved work record");
            let _ = self.host.state_delete(&key).await;
            return Ok(());
        };
        let now_ms = self.now_ms();
        if record
            .directive
            .expires_at_ms
            .is_some_and(|end| end <= now_ms)
        {
            let _ = self.host.state_delete(&key).await;
            return Ok(());
        }
        let snap = self.snapshot_for_body(body_id);
        if snap.safety_locked
            || !matches!(snap.state, SessionState::Detached | SessionState::ReadyIdle)
            || snap
                .bound_bot_id
                .as_ref()
                .is_some_and(|id| *id != record.owner)
        {
            return Ok(());
        }
        let rules_text = if record.directive.rules.is_empty() {
            "none".to_owned()
        } else {
            sanitize_untrusted_text(&record.directive.rules.join(" / "), 960)
        };
        let params_clause = if record.directive.params.is_empty() {
            String::new()
        } else if let Ok(compact) = serde_json::to_string(&record.directive.params) {
            format!(" Parameters: {}.", sanitize_untrusted_text(&compact, 640))
        } else {
            String::new()
        };
        let text = format!(
            "Connection restored for {body_id}. An earlier activity was interrupted. Inspect current surroundings, state, and any prior effects before deciding whether to resume or re-attach. Previous goal: {}. Constraints: {}.{params_clause}",
            sanitize_untrusted_text(&record.directive.intent, 640),
            rules_text,
        );
        match self
            .host
            .bot_talk(
                &record.owner,
                vec![Part::text(text)],
                proto::event::Priority::Normal,
                Some(format!(
                    "embodied:interrupted_work:{body_id}:{}",
                    record.directive.created_at_ms
                )),
            )
            .await
        {
            Ok(_) => {
                // Consume the interrupted-work record once notified so subsequent reconnects never spam.
                let _ = self.host.state_delete(&key).await;
                Ok(())
            }
            Err(EmbodiedError::NotFound(_) | EmbodiedError::Conflict(_)) => {
                // Former owner Bot was closed or deleted: prune poisoned saved-work record.
                warn!(%body_id, owner = %record.owner, "pruning saved work record for closed or missing owner bot");
                let _ = self.host.state_delete(&key).await;
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    /// Reasserts a hold on a new transport. A reconnect is never a release.
    pub(crate) async fn sync_control_hold(&self, body_id: &str) -> Result<()> {
        let (directive_revision, state) = self.current_revision_and_state(body_id);
        let (mode, reason) = match state {
            SessionState::SafetyLocked => {
                (BodyControlMode::SafetyLock, "Control remains safety-locked")
            }
            SessionState::EmergencyHold => (
                BodyControlMode::EmergencyHold,
                "Control remains in emergency hold",
            ),
            SessionState::PausedByHuman => (
                BodyControlMode::Manual,
                "Control remains paused by a person",
            ),
            SessionState::ReadyIdle | SessionState::CerebellumActive => (
                BodyControlMode::Release,
                "Control session active and unlocked",
            ),
            SessionState::Detached | SessionState::BrainToolActive => return Ok(()),
        };
        if let Some(handle) = self.bodies.connection_handle(body_id) {
            handle
                .control(BodyControlCommand {
                    mode,
                    directive_revision,
                    reason: reason.to_owned(),
                })
                .await?;
        }
        Ok(())
    }

    pub(super) async fn publish_projection_context(&self, body_id: &str) -> Result<()> {
        if self
            .bodies
            .handshake(body_id)
            .is_none_or(|h| !h.supports_projection_context)
        {
            return Ok(());
        }
        let context = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .and_then(|session| session.directive.as_ref().map(BodyProjectionContext::from));
        if let (Some(handle), Some(context)) = (self.bodies.connection_handle(body_id), context) {
            handle
                .send(BodyOutboundEnvelope::ProjectionContext(context))
                .await?;
        }
        Ok(())
    }
}
