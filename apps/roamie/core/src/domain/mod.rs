// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Synchronous channel state. A host serializes observations for one session at a time.

mod avatar_intent;
mod bot;

pub use bot::BotTimeline;
mod conversation;
mod trajectory;
mod voice;

use conversation::ConversationState;
use trajectory::TrajectoryTracker;
use voice::VoiceInteraction;

use crate::{
    Result, RoamieError,
    contract::{
        chat::ChatSnapshot,
        connection::{AuthenticationState, SessionEnvironment},
        events::{ProjectionRevisions, RoamieEvent, SessionSnapshot, SnapshotVersion},
        machine::SessionId,
        voice::VoiceEffect,
    },
};

#[derive(Clone, Copy)]
enum Projection {
    Conversation,
    Trajectories,
    Voice,
    Environment,
}

/// The local projection for one paired channel. All callbacks carry the session that started the work.
pub struct ChatSession {
    version: SnapshotVersion,
    environment: SessionEnvironment,
    conversation: ConversationState,
    trajectories: TrajectoryTracker,
    voice: VoiceInteraction,
}

impl ChatSession {
    pub fn new(session_id: SessionId, environment: SessionEnvironment) -> Self {
        Self {
            version: SnapshotVersion {
                session_id,
                revision: 0,
                projections: ProjectionRevisions::default(),
            },
            environment,
            conversation: ConversationState::default(),
            trajectories: TrajectoryTracker::default(),
            voice: VoiceInteraction::default(),
        }
    }

    pub const fn environment(&self) -> SessionEnvironment {
        self.environment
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
                history: self.history_progress(),
                delivery_requires_reconnect: self.delivery_requires_reconnect(),
                messages: self.messages().cloned().collect(),
                outbox: self.outbox_entries().cloned().collect(),
                active_trajectories: self.active_trajectories().cloned().collect(),
            },
            voice: self.voice_snapshot(),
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

    /// Every published transition advances the global revision once, even if several
    /// projections change together. Entry points check for exhaustion before mutation.
    fn advance_revision(&mut self, projection: Projection) {
        self.version.revision += 1;
        self.mark_updated(projection);
    }

    fn mark_updated(&mut self, projection: Projection) {
        let versions = &mut self.version.projections;
        let revision = match projection {
            Projection::Conversation => &mut versions.conversation,
            Projection::Trajectories => &mut versions.trajectories,
            Projection::Voice => &mut versions.voice,
            Projection::Environment => &mut versions.environment,
        };
        *revision = self.version.revision;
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
        self.conversation.start_connection();
        self.trajectories.clear();
        self.version = SnapshotVersion {
            session_id: next,
            revision: 0,
            projections: ProjectionRevisions::default(),
        };
        self.environment = environment;
        Ok(self.reset_voice_state())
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
        // OS facts can change while a credential remains blocked. No host
        // observation can revive or extend the authority of a retired session.
        if next.authentication != self.environment.authentication
            || next.planes != self.environment.planes
            || next.signal != self.environment.signal
            || next.data != self.environment.data
        {
            self.require_recoverable_identity()?;
        }
        if self.environment.authentication == AuthenticationState::Expired
            && next.authentication == AuthenticationState::Authenticated
        {
            return Err(RoamieError::AuthenticationExpired);
        }
        self.environment = next;
        self.advance_revision(Projection::Environment);
        if next.require_delivery_connection().is_err() {
            if self.conversation.connection_lost() {
                self.mark_updated(Projection::Conversation);
            }
            if self.trajectories.clear() {
                self.mark_updated(Projection::Trajectories);
            }
        }
        let before = self.voice_snapshot();
        let effect = self.reconcile_voice_environment();
        if before != self.voice_snapshot() {
            self.mark_updated(Projection::Voice);
        }
        Ok(effect)
    }
}
