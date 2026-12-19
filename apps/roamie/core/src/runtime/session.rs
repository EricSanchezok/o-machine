// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session owns the working copy and all connection-specific scheduling state.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::time::Instant;

use super::{
    RuntimeError, RuntimeResult, RuntimeStatus,
    blob::Uploads,
    chat::PendingRequest,
    machine,
    transport::{Observation, Transport},
    worker::Resources,
};
use crate::{
    RoamieError,
    contract::{
        connection::{AuthenticationState, ConnectionState, SessionEnvironment},
        identifiers::{LocalMessageId, SessionGeneration},
        machine::SessionId,
        voice::{VoiceConversationState, VoiceEffect, VoiceSnapshot},
    },
    storage::{Pairing, StoredSession},
};

// A native callback can outlive an entire worker, including a switch away and back.
fn next_id(pairing: &Pairing) -> RuntimeResult<SessionId> {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    let previous = GENERATION
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| RoamieError::CounterExhausted)?;
    Ok(SessionId {
        channel: pairing.channel().clone(),
        generation: SessionGeneration::new(previous + 1)?,
    })
}

pub(super) struct Session {
    pub id: SessionId,
    pub pairing: Pairing,
    pub stored: StoredSession,
    pub transport: Option<Transport>,
    pub pending: Option<PendingRequest>,
    pub uploads: Uploads,
    pub bot_revision: u64,
    pub signal_error: Option<RuntimeError>,
    pub last_error: Option<RuntimeError>,
    pub retry_count: u32,
    pub retry_at: Option<Instant>,
    reply_wait: Option<(LocalMessageId, Instant)>,
}

impl Session {
    pub(super) fn open(pairing: Pairing, resources: &mut Resources) -> RuntimeResult<Self> {
        let id = next_id(&pairing)?;
        let client = machine::client(resources, &pairing)?;
        let connect = resources.host.can_connect();
        let environment = SessionEnvironment {
            application: resources.host.application,
            network: resources.host.network,
            device: resources.host.device,
            authentication: AuthenticationState::Authenticated,
            planes: pairing.profile().planes,
            data: if connect {
                ConnectionState::Connecting
            } else {
                ConnectionState::Disconnected
            },
            signal: ConnectionState::Disconnected,
        };
        let stored = resources.store.restore_session(
            &pairing,
            &id,
            environment,
            resources.config.history_window,
        )?;
        let transport =
            connect.then(|| Transport::start(client, pairing.profile().clone(), &resources.config));
        Ok(Self {
            id,
            pairing,
            stored,
            transport,
            pending: None,
            uploads: Uploads::default(),
            bot_revision: 0,
            signal_error: None,
            last_error: None,
            retry_count: 0,
            retry_at: None,
            reply_wait: None,
        })
    }

    pub(super) fn status(&self) -> RuntimeResult<RuntimeStatus> {
        let chat = self.stored.chat()?;
        Ok(RuntimeStatus {
            version: Some(chat.version().clone()),
            environment: Some(chat.environment()),
            history: Some(chat.history_progress()),
            voice: Some(chat.voice_snapshot()),
            last_error: self.last_error,
            signal_error: self.signal_error,
            bot_revision: self.bot_revision,
            upload_error: self.uploads.failure(),
            maintenance_error: None,
        })
    }

    pub(super) fn stop(&mut self, resources: &Resources) {
        self.transport = None;
        if !self
            .stored
            .chat()
            .is_ok_and(|chat| chat.voice_snapshot() == VoiceSnapshot::default())
        {
            resources.emit(&self.id, Some(VoiceEffect::StopAudio));
        }
    }

    pub(super) fn update_environment(
        &mut self,
        resources: &mut Resources,
        next: SessionEnvironment,
    ) -> RuntimeResult<()> {
        let effect = resources.store.transition(&mut self.stored, |chat| {
            chat.update_environment(next, &self.id)
        })?;
        resources.emit(&self.id, effect);
        Ok(())
    }

    pub(super) fn disconnect(
        &mut self,
        resources: &mut Resources,
        error: Option<RuntimeError>,
    ) -> RuntimeResult<()> {
        self.transport = None;
        self.pending = None;
        self.uploads = Uploads::default();
        self.signal_error = None;
        self.retry_at = None;
        self.last_error = error;
        let mut environment = self.stored.chat()?.environment();
        environment.application = resources.host.application;
        environment.network = resources.host.network;
        environment.device = resources.host.device;
        environment.signal = ConnectionState::Disconnected;
        environment.data = ConnectionState::Disconnected;
        match error {
            Some(RuntimeError::Domain(RoamieError::AuthenticationExpired)) => {
                environment.authentication = AuthenticationState::Expired;
            }
            Some(RuntimeError::Domain(RoamieError::TokenRevoked)) => {
                environment.authentication = AuthenticationState::Revoked;
            }
            Some(RuntimeError::Domain(
                RoamieError::MachineIdentityMismatch | RoamieError::ChannelMismatch,
            )) => environment.authentication = AuthenticationState::IdentityMismatch,
            Some(failure) if failure.transient() && resources.host.can_connect() => {
                if let Some(delay) = resources.config.reconnect.next_delay(self.retry_count) {
                    self.retry_count = self.retry_count.saturating_add(1);
                    self.retry_at = Some(Instant::now() + delay.max(Duration::from_millis(10)));
                    environment.data = ConnectionState::Reconnecting;
                }
            }
            _ => {}
        }
        self.update_environment(resources, environment)
    }

    pub(super) fn idle(&self) -> bool {
        self.pending.is_none()
            && self.retry_at.is_none()
            && self.uploads.idle()
            && self.stored.chat().is_ok_and(|chat| {
                chat.voice_snapshot() == VoiceSnapshot::default()
                    && !matches!(
                        chat.environment().data,
                        ConnectionState::Connecting | ConnectionState::Reconnecting
                    )
            })
    }

    pub(super) fn observe(
        &mut self,
        observation: Observation,
        resources: &mut Resources,
    ) -> RuntimeResult<()> {
        resources.store.check_pairing(&self.pairing)?;
        match observation {
            Observation::Connected => {
                let mut environment = self.stored.chat()?.environment();
                environment.data = ConnectionState::Connected;
                if environment.planes.control {
                    environment.signal = ConnectionState::Connecting;
                    self.transport
                        .as_mut()
                        .ok_or(RuntimeError::Interrupted)?
                        .start_signals(&resources.config);
                }
                self.update_environment(resources, environment)
            }
            Observation::Disconnected(error) => Err(error),
            Observation::Frame(frame) => self.receive(frame, resources),
            Observation::Uploaded(upload) => self.finish_upload(resources, upload),
            Observation::Signal(state, error) => {
                self.signal_error = error;
                let mut environment = self.stored.chat()?.environment();
                environment.signal = state;
                self.update_environment(resources, environment)
            }
            Observation::Roster(result) => {
                match result.and_then(|bots| {
                    Ok(resources.store.replace_bot_activity(&self.pairing, &bots)?)
                }) {
                    Ok(()) => {
                        self.bot_revision = self.bot_revision.saturating_add(1);
                        self.signal_error = None;
                    }
                    Err(error) => self.signal_error = Some(error),
                }
                Ok(())
            }
        }
    }

    pub(super) fn drive(&mut self, resources: &mut Resources) -> RuntimeResult<()> {
        match self.stored.chat()?.voice_snapshot().conversation {
            VoiceConversationState::Idle => self.reply_wait = None,
            VoiceConversationState::AwaitingReply { local_message_id } => {
                if self.reply_wait.is_none_or(|(id, _)| id != local_message_id) {
                    self.reply_wait = Some((
                        local_message_id,
                        Instant::now() + resources.config.reply_wait_timeout,
                    ));
                }
            }
        }
        if self.stored.chat()?.environment().data == ConnectionState::Connected {
            self.schedule_channel(resources)?;
        }
        Ok(())
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        [
            self.retry_at,
            self.pending.as_ref().map(|p| p.deadline),
            self.reply_wait.map(|(_, when)| when),
            self.uploads.retry_at(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn expire(&mut self, resources: &mut Resources, now: Instant) -> RuntimeResult<()> {
        if let Some((id, when)) = self.reply_wait
            && when <= now
        {
            resources.store.transition(&mut self.stored, |chat| {
                chat.expire_reply_wait(id, &self.id)
            })?;
            self.reply_wait = None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.deadline <= now)
        {
            return Err(RuntimeError::TimedOut);
        }
        self.uploads.retry_due(now);
        Ok(())
    }
}
