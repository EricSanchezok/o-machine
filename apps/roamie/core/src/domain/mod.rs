// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Synchronous channel state. A host serializes observations for one session at a time.

mod avatar_intent;
mod channel_history;
mod message_delivery;
mod recovery;
mod trajectory;
mod voice_interaction;

use std::collections::BTreeMap;

use indexmap::IndexMap;

use crate::{
    Result, RoamieError,
    contract::{
        chat::{ChatMessage, ChatSnapshot, HistoryProgress, TrajectoryState},
        connection::{AuthenticationState, SessionEnvironment, SynchronizationState},
        delivery::{MessageDeliveryState, OutboxEntry},
        events::{RoamieEvent, SessionSnapshot, SnapshotVersion},
        identifiers::{ChannelEventId, LocalMessageId, TurnId},
        machine::SessionId,
        voice::{VoiceEffect, VoiceSnapshot},
    },
};

/// The local projection for one paired channel. All callbacks carry the session that started the work.
pub struct ChatSession {
    version: SnapshotVersion,
    environment: SessionEnvironment,
    progress: HistoryProgress,
    messages: BTreeMap<ChannelEventId, ChatMessage>,
    local_events: BTreeMap<LocalMessageId, ChannelEventId>,
    pending_event_owners: BTreeMap<ChannelEventId, LocalMessageId>,
    outbox: IndexMap<LocalMessageId, OutboxEntry>,
    active_trajectories: BTreeMap<TurnId, TrajectoryState>,
    voice: VoiceSnapshot,
    last_voice_operation: u64,
}

impl ChatSession {
    pub fn new(session_id: SessionId, environment: SessionEnvironment) -> Self {
        Self {
            version: SnapshotVersion {
                session_id,
                revision: 0,
            },
            environment,
            progress: HistoryProgress {
                last_seen_event_id: None,
                last_synchronized_event_id: None,
                oldest_loaded_event_id: None,
                synchronization: SynchronizationState::Pending,
            },
            messages: BTreeMap::new(),
            local_events: BTreeMap::new(),
            pending_event_owners: BTreeMap::new(),
            outbox: IndexMap::new(),
            active_trajectories: BTreeMap::new(),
            voice: VoiceSnapshot::default(),
            last_voice_operation: 0,
        }
    }

    pub const fn version(&self) -> &SnapshotVersion {
        &self.version
    }

    pub fn change_since(&self, previous: &SnapshotVersion) -> Option<RoamieEvent> {
        (previous != &self.version).then(|| RoamieEvent::SnapshotChanged {
            version: self.version.clone(),
        })
    }

    /// Clones the currently loaded window. High-frequency observers can compare versions first.
    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            version: self.version.clone(),
            environment: self.environment,
            chat: ChatSnapshot {
                history: self.progress,
                messages: self.messages.values().cloned().collect(),
                outbox: self.outbox.values().cloned().collect(),
                active_trajectories: self.active_trajectories.values().cloned().collect(),
            },
            voice: self.voice,
            avatar: self.avatar_intent(),
        }
    }

    fn require_current(&self, session_id: &SessionId) -> Result<()> {
        if &self.version.session_id != session_id {
            return Err(RoamieError::StaleSession);
        }
        if self.version.revision == u32::MAX {
            return Err(RoamieError::CounterExhausted);
        }
        Ok(())
    }

    fn require_active(&self, session_id: &SessionId) -> Result<()> {
        self.require_current(session_id)?;
        self.environment.require_authenticated()
    }

    fn changed(&mut self) {
        self.version.revision += 1;
    }

    /// Replace the callback scope after a transport restart. A different pairing owns a separate session.
    pub fn reconnect(
        &mut self,
        next: SessionId,
        environment: SessionEnvironment,
    ) -> Result<Option<VoiceEffect>> {
        let current = &self.version.session_id;
        if next.channel != current.channel {
            return Err(RoamieError::ChannelMismatch);
        }
        if next.generation <= current.generation {
            return Err(RoamieError::StaleSession);
        }
        self.require_recoverable_identity()?;
        self.invalidate_connection();
        self.version = SnapshotVersion {
            session_id: next,
            revision: 0,
        };
        self.environment = environment;
        Ok(self.interrupt_audio())
    }

    /// Revocation and identity mismatch require a new verified pairing.
    fn require_recoverable_identity(&self) -> Result<()> {
        match self.environment.authentication {
            AuthenticationState::Revoked => Err(RoamieError::TokenRevoked),
            AuthenticationState::IdentityMismatch => Err(RoamieError::MachineIdentityMismatch),
            _ => Ok(()),
        }
    }

    pub fn update_environment(
        &mut self,
        next: SessionEnvironment,
        session_id: &SessionId,
    ) -> Result<Option<VoiceEffect>> {
        self.require_current(session_id)?;
        if self.environment == next {
            return Ok(None);
        }
        self.require_recoverable_identity()?;
        if self.environment.authentication == AuthenticationState::Expired
            && next.authentication == AuthenticationState::Authenticated
        {
            return Err(RoamieError::AuthenticationExpired);
        }
        self.environment = next;
        if next.require_delivery_connection().is_err() {
            self.invalidate_connection();
        }
        let effect = if self.voice_is_supported() {
            None
        } else {
            self.interrupt_audio()
        };
        self.changed();
        Ok(effect)
    }

    fn invalidate_connection(&mut self) {
        self.active_trajectories.clear();
        self.progress.synchronization = SynchronizationState::Pending;
        for entry in self.outbox.values_mut() {
            if entry.delivery == MessageDeliveryState::Sending {
                entry.delivery = MessageDeliveryState::OutcomeUnknown;
            }
        }
    }
}
