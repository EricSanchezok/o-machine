// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stable pairing identity and ephemeral callback scope.

use std::fmt;

use proto::{MachineId, PlaneAccess, SourceId, pairing::PairingTicket};
use serde::{Deserialize, Serialize};

use super::identifiers::SessionGeneration;
use crate::{Result, RoamieError};

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentity {
    pub machine_id: MachineId,
    pub source_id: SourceId,
}

impl fmt::Debug for ChannelIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChannelIdentity")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineProfile {
    pub channel: ChannelIdentity,
    pub display_name: String,
    pub planes: PlaneAccess,
}

/// A preview is untrusted until SDK redemption verifies the machine's live proof.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PairingPreview {
    pub machine_id: MachineId,
    pub expires_at_ms: i64,
}

impl fmt::Debug for PairingPreview {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairingPreview")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

impl PairingPreview {
    pub fn from_uri(uri: &str, now_ms: i64) -> Result<Self> {
        let ticket = PairingTicket::from_uri(uri).map_err(|_| RoamieError::InvalidPairingTicket)?;
        if ticket.expires_at <= now_ms {
            return Err(RoamieError::PairingTicketExpired);
        }
        Ok(Self {
            machine_id: ticket.machine_id,
            expires_at_ms: ticket.expires_at,
        })
    }
}

/// The runtime carries the generation across every reconnect and machine switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionId {
    pub channel: ChannelIdentity,
    pub generation: SessionGeneration,
}

impl SessionId {
    pub fn successor(&self, channel: ChannelIdentity) -> Result<Self> {
        let next = self
            .generation
            .get()
            .checked_add(1)
            .ok_or(RoamieError::CounterExhausted)?;
        Ok(Self {
            channel,
            generation: SessionGeneration::new(next)?,
        })
    }
}

impl fmt::Debug for MachineProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MachineProfile")
            .field("planes", &self.planes)
            .finish_non_exhaustive()
    }
}
