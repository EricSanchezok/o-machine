// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Enqueue control commands only for their current owner and wait for the matching acknowledgement.

use std::time::Duration;
use tokio::sync::watch;

use super::SessionCoordinator;
use super::state::{BodySession, ControlProgress};
use crate::contract::{BodyControlCommand, BodyOutboundEnvelope};

pub(super) struct PendingControl {
    acknowledgements: watch::Receiver<ControlProgress>,
    connection_generation: u64,
}

impl SessionCoordinator {
    /// Recheck ownership after waiting for transport capacity. A hot binding
    /// change can invalidate a pause without changing the directive revision.
    pub(super) async fn send_control_if_current(
        &self,
        body_id: &str,
        cmd: BodyControlCommand,
        applies: impl FnOnce(&BodySession) -> bool,
    ) -> Option<PendingControl> {
        let handle = self.bodies.connection_handle(body_id)?;
        let permit = handle.reserve_command().await.ok()?;
        let sessions = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get(body_id)?;
        if session.directive_revision != cmd.directive_revision
            || !applies(session)
            || !self
                .bodies
                .is_current_connection(body_id, handle.connection_id())
        {
            return None;
        }
        let acknowledgements = session.control_ack_tx.subscribe();
        let connection_generation = acknowledgements.borrow().connection_generation;
        permit.send(BodyOutboundEnvelope::Control(cmd));
        Some(PendingControl {
            acknowledgements,
            connection_generation,
        })
    }

    async fn send_stop_and_wait_for_ack(&self, body_id: &str, cmd: BodyControlCommand) {
        const CONTROL_ACK_BARRIER_TIMEOUT_MS: u64 = 1_500;
        let target_revision = cmd.directive_revision;
        let Some(PendingControl {
            mut acknowledgements,
            connection_generation,
        }) = self.send_control_if_current(body_id, cmd, |_| true).await
        else {
            return;
        };
        let _ = tokio::time::timeout(
            Duration::from_millis(CONTROL_ACK_BARRIER_TIMEOUT_MS),
            acknowledgements.wait_for(|progress| {
                progress.connection_generation != connection_generation
                    || progress.acknowledged_revision >= target_revision
            }),
        )
        .await;
    }

    pub(super) async fn send_stop_and_clear_work(
        &self,
        body_id: &str,
        cmd: BodyControlCommand,
        reset_pair: Option<(String, String)>,
    ) {
        let stopped_revision = cmd.directive_revision;
        self.send_stop_and_wait_for_ack(body_id, cmd).await;
        self.clear_work_if_current(body_id, stopped_revision).await;
        if let Some((controller, remote_session)) = reset_pair
            && self.current_revision_and_state(body_id).0 == stopped_revision
        {
            self.cerebellums
                .reset_session(&controller, &remote_session)
                .await;
        }
    }
}
