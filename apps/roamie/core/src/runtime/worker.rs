// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Serialize storage and commands on a dedicated thread. No command waits on network I/O.

use super::{
    AudioRequest, HostState, RuntimeConfig, RuntimeError, RuntimeResult, RuntimeStatus,
    session::Session, transport::Observation,
};
use crate::{
    contract::{machine::SessionId, voice::VoiceEffect},
    layout::RoamieLayout,
    storage::{LocalStore, Pairing, SecretVault, StorageError},
};
use std::sync::Arc;
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

pub(super) type Command = Box<dyn FnOnce(&mut Worker) + Send>;

pub(super) struct Resources {
    pub store: LocalStore,
    pub vault: Arc<dyn SecretVault>,
    pub config: RuntimeConfig,
    pub host: HostState,
    pub pairing_cancelled: sdk::CancelToken,
    audio: Box<dyn Fn(AudioRequest) + Send>,
}

impl Resources {
    pub(super) fn cancel_pairing(&mut self) {
        self.pairing_cancelled.cancel();
        self.pairing_cancelled = sdk::CancelToken::new();
    }

    pub(super) fn emit(&self, session_id: &SessionId, effect: Option<VoiceEffect>) {
        if let Some(effect) = effect {
            (self.audio)(AudioRequest {
                session_id: session_id.clone(),
                effect,
            });
        }
    }
}

pub(super) struct Worker {
    pub resources: Resources,
    pub active: Option<Session>,
    pub stopping: bool,
    updates: watch::Sender<RuntimeStatus>,
    idle_at: Option<Instant>,
    pub maintenance_error: Option<RuntimeError>,
    failure: Option<RuntimeError>,
}

impl Worker {
    pub(super) fn open(
        layout: &RoamieLayout,
        vault: Arc<dyn SecretVault>,
        host: HostState,
        config: RuntimeConfig,
        audio: Box<dyn Fn(AudioRequest) + Send>,
        updates: watch::Sender<RuntimeStatus>,
    ) -> RuntimeResult<Self> {
        let store = LocalStore::open(layout)?;
        let mut resources = Resources {
            store,
            vault,
            config,
            host,
            audio,
            pairing_cancelled: sdk::CancelToken::new(),
        };
        let maintenance_error = resources.cleanup().err();
        let idle_at = Some(Instant::now() + resources.config.idle_interval);
        Ok(Self {
            resources,
            active: None,
            stopping: false,
            updates,
            idle_at,
            maintenance_error,
            failure: None,
        })
    }

    pub(super) fn activate(&mut self, pairing: Pairing) -> RuntimeResult<SessionId> {
        let session = Session::open(pairing, &mut self.resources)?;
        self.deactivate();
        let id = session.id.clone();
        self.active = Some(session);
        Ok(id)
    }

    pub(super) fn resume(&mut self) -> RuntimeResult<()> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        if !self.resources.host.can_connect()
            || active.last_error.is_some_and(|error| !error.transient())
        {
            return Ok(());
        }
        let pairing = active.pairing.clone();
        if let Err(error) = self.activate(pairing) {
            self.fail(error);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn deactivate(&mut self) {
        if let Some(mut session) = self.active.take() {
            session.stop(&self.resources);
        }
        self.failure = None;
    }

    pub(super) fn fail(&mut self, error: RuntimeError) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if error != RuntimeError::Storage(StorageError::PairingRemoved)
            && active.disconnect(&mut self.resources, Some(error)).is_ok()
        {
            return;
        }
        // A failed transaction can consume the working copy. Never publish its uncommitted state.
        let pairing = active.pairing.clone();
        self.deactivate();
        if error.transient() {
            if let Err(recovery) = self.activate(pairing) {
                self.failure = Some(recovery);
            }
        } else {
            self.failure = Some(error);
        }
    }

    pub(super) fn settle(&mut self) {
        if let Some(active) = self.active.as_mut()
            && let Err(error) = active.drive(&mut self.resources)
        {
            self.fail(error);
        }
        let mut status = self
            .active
            .as_ref()
            .and_then(|session| session.status().ok())
            .unwrap_or_else(|| RuntimeStatus {
                last_error: self.failure,
                ..RuntimeStatus::default()
            });
        status.maintenance_error = self.maintenance_error;
        self.updates.send_if_modified(|current| {
            if *current == status {
                return false;
            }
            *current = status;
            true
        });
    }

    fn observe(&mut self, event: Observation) {
        if let Some(session) = self.active.as_mut()
            && let Err(error) = session.observe(event, &mut self.resources)
        {
            self.fail(error);
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(session) = self.active.as_mut() {
            if session.retry_at.is_some_and(|when| when <= now) {
                let attempts = session.retry_count;
                let pairing = session.pairing.clone();
                match self.activate(pairing) {
                    Ok(_) => {
                        if let Some(active) = &mut self.active {
                            active.retry_count = attempts;
                        }
                    }
                    Err(error) => self.fail(error),
                }
            } else if let Err(error) = session.expire(&mut self.resources, now) {
                self.fail(error);
            }
        }
        if self.idle_at.is_some_and(|when| when <= now) {
            if self.active.as_ref().is_some_and(|session| !session.idle()) {
                self.idle_at = Some(now + self.resources.config.idle_interval);
                return;
            }
            self.idle_at = None;
            let report = self.resources.maintain();
            self.maintenance_error = report.as_ref().err().copied();
            if report.is_ok_and(|remaining| remaining > 0) {
                self.idle_at = Some(Instant::now() + self.resources.config.idle_interval);
            }
        }
    }

    pub(super) async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        while !self.stopping {
            let deadline = self
                .active
                .as_ref()
                .and_then(Session::deadline)
                .into_iter()
                .chain(self.idle_at)
                .min();
            let transport = self
                .active
                .as_mut()
                .and_then(|session| session.transport.as_mut());
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break; };
                    self.idle_at = Some(Instant::now() + self.resources.config.idle_interval);
                    command(&mut self);
                    continue;
                }
                observation = async {
                    match transport {
                        Some(link) => link.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.idle_at = Some(Instant::now() + self.resources.config.idle_interval);
                    self.observe(observation);
                }
                () = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => self.tick(),
            }
            self.settle();
        }
        self.resources.cancel_pairing();
        self.deactivate();
        self.settle();
    }
}
