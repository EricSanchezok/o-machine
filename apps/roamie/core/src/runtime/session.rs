// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session owns the working copy and all connection-specific scheduling state.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::time::Instant;

use super::{
    RuntimeError, RuntimeResult, RuntimeStatus,
    chat::PendingRequest,
    machine,
    selection::RecoveryState,
    transport::{Observation, Transport},
    upload_budget::UploadBudget,
    uploads::Uploads,
    worker::Resources,
};
use crate::{
    RoamieError,
    capture::MicrophoneInput,
    contract::{
        connection::{AuthenticationState, ConnectionState, SessionEnvironment},
        delivery::MessageEnqueueReceipt,
        identifiers::{LocalMessageId, SessionGeneration, VoiceOperationId},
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
    pub location_signals: std::sync::Arc<super::location::LocationSignals>,
    pub uploads: Uploads,
    pub downloads: super::downloads::SessionDownloads,
    pub answers: std::sync::Arc<om_ext_ui::client::AnswerSession>,
    pub bot_revision: u64,
    pub bot_threads: super::bot::BotThreads,
    pub signal_error: Option<RuntimeError>,
    pub recovery: RecoveryState,
    pub capture: Option<(VoiceOperationId, Arc<MicrophoneInput>)>,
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
        resources.store.remember_activation(&pairing)?;
        let transport =
            connect.then(|| Transport::start(client, pairing.profile().clone(), &resources.config));
        Ok(Self {
            id,
            pairing,
            stored,
            transport,
            pending: None,
            location_signals: std::sync::Arc::default(),
            uploads: Uploads::default(),
            downloads: super::downloads::SessionDownloads::default(),
            answers: std::sync::Arc::default(),
            bot_revision: 0,
            bot_threads: super::bot::BotThreads::default(),
            signal_error: None,
            recovery: RecoveryState::default(),
            capture: None,
            reply_wait: None,
        })
    }

    pub(super) fn admit_outbox_if<T>(
        &mut self,
        commit: impl FnOnce(&mut StoredSession, &SessionId) -> RuntimeResult<T>,
        admitted: impl FnOnce(&T) -> bool,
    ) -> RuntimeResult<T> {
        let outcome = commit(&mut self.stored, &self.id)?;
        if admitted(&outcome) {
            self.location_signals.request_refresh();
        }
        Ok(outcome)
    }

    pub(super) fn admit_outbox(
        &mut self,
        commit: impl FnOnce(&mut StoredSession, &SessionId) -> RuntimeResult<MessageEnqueueReceipt>,
    ) -> RuntimeResult<MessageEnqueueReceipt> {
        self.admit_outbox_if(commit, |_| true)
    }

    pub(super) fn status(&self) -> RuntimeResult<RuntimeStatus> {
        let chat = self.stored.chat()?;
        Ok(RuntimeStatus {
            version: Some(chat.version().clone()),
            environment: Some(chat.environment()),
            history: Some(chat.history_progress()),
            voice: Some(chat.voice_snapshot()),
            last_error: self.recovery.last_error,
            signal_error: self.signal_error,
            bot_revision: self.bot_revision,
            progress: None,
            upload_error: self.upload_failures()?.next(),
            upload_revision: self.uploads.revision,
            upload_progress: self.uploads.progress(),
            maintenance_error: None,
        })
    }

    pub(super) fn discard_capture(&mut self) {
        if let Some((_, input)) = self.capture.take() {
            input.discard();
        }
    }

    pub(super) fn emit_voice_effect(&mut self, resources: &Resources, effect: Option<VoiceEffect>) {
        if matches!(
            effect,
            Some(VoiceEffect::StopAudio | VoiceEffect::StopCapture { .. })
        ) {
            self.discard_capture();
        }
        resources.emit(&self.id, effect);
    }

    pub(super) fn stop(&mut self, resources: &Resources) {
        self.transport = None;
        self.discard_capture();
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
        self.emit_voice_effect(resources, effect);
        Ok(())
    }

    pub(super) fn disconnect(
        &mut self,
        resources: &mut Resources,
        error: Option<RuntimeError>,
    ) -> RuntimeResult<()> {
        self.transport = None;
        self.bot_threads = super::bot::BotThreads::default();
        self.pending = None;
        self.uploads.reset();
        self.signal_error = None;
        let mut environment = self.stored.chat()?.environment();
        if self.recovery.last_error != error {
            self.recovery.record(error, resources);
        }
        environment.application = resources.host.application;
        environment.network = resources.host.network;
        environment.device = resources.host.device;
        environment.signal = ConnectionState::Disconnected;
        environment.data = ConnectionState::Disconnected;
        if let Some(authentication) = error.and_then(RuntimeError::authentication_failure) {
            environment.authentication = authentication;
            // Commit any in-flight delivery transition before closing the
            // local store to this pairing. A failed transition still denies access.
            let updated = self.update_environment(resources, environment);
            resources.deny_access(&self.pairing, authentication)?;
            return updated;
        } else if self.recovery.retry_at.is_some() && resources.host.can_connect() {
            environment.data = ConnectionState::Reconnecting;
        }
        self.update_environment(resources, environment)
    }

    pub(super) fn idle(&self) -> bool {
        self.pending.is_none()
            && self.recovery.retry_at.is_none()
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
            Observation::RuntimeChanged => {
                self.location_signals.notify_runtime_changed();
                Ok(())
            }
            Observation::BotThreadEnded => {
                self.bot_threads.release_cancelled();
                Ok(())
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

    pub(super) fn deadline(&self, upload_budget: &UploadBudget) -> Option<Instant> {
        [
            self.pending.as_ref().map(|p| p.deadline),
            self.reply_wait.map(|(_, when)| when),
            self.upload_deadline(upload_budget),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn expire(&mut self, resources: &mut Resources, now: Instant) -> RuntimeResult<()> {
        if let Some((id, when)) = self.reply_wait
            && when <= now
        {
            let effect = resources.store.transition(&mut self.stored, |chat| {
                chat.expire_reply_wait(id, &self.id)
            })?;
            self.emit_voice_effect(resources, Some(effect));
            self.reply_wait = None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.deadline <= now)
        {
            return Err(RuntimeError::TimedOut);
        }
        Ok(())
    }
}
