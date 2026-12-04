// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability Plane remote-node authentication, group registration, and outbound invocation
//! frame routing on [`Gateway`].

use proto::capability::CapabilityGroup;
use proto::event::Source;
use proto::wire::{CapabilityNodeFrame, CapabilityServerFrame};
use tokio::sync::mpsc;

use crate::capability::CapabilitySession;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;

/// Bounded command channel depth per connected remote capability node.
const CAPABILITY_CHANNEL_CAPACITY: usize = 128;

impl Gateway {
    /// Authenticates a remote capability provider and registers its [`CapabilityGroup`]s.
    pub fn connect_capability(
        &self,
        token: &str,
        source: &Source,
        groups: Vec<CapabilityGroup>,
    ) -> Result<(CapabilitySession, mpsc::Receiver<CapabilityServerFrame>)> {
        let (token_id, policy) = self.tokens.authenticate_with_id(token)?;
        if !policy.planes.capability {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks capability-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot register capabilities as '{}'",
                policy.source_id, source.id
            )));
        }

        let (inbound_tx, inbound_rx) = mpsc::channel(CAPABILITY_CHANNEL_CAPACITY);
        let session = self
            .capabilities
            .register_remote(token_id, source, groups, &inbound_tx)?;
        Ok((session, inbound_rx))
    }

    /// Processes an outbound frame from an authenticated remote [`CapabilitySession`].
    pub fn handle_capability_frame(
        &self,
        session: &CapabilitySession,
        frame: CapabilityNodeFrame,
    ) -> Result<bool> {
        match frame {
            CapabilityNodeFrame::Register { .. } => Err(KernelError::InvalidArgument(
                "initial registration must use connect_capability; reconnect to refresh groups"
                    .to_owned(),
            )),
            CapabilityNodeFrame::InvokeProgress { call_id, message } => Ok(self
                .capabilities
                .record_remote_progress(session.source_id(), &call_id, message.as_deref())),
            result @ CapabilityNodeFrame::InvokeResult { .. } => Ok(self
                .capabilities
                .complete_remote_call(session.source_id(), result)),
        }
    }
}
