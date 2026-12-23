// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Serialize storage and commands on a dedicated thread. No command waits on network I/O.

use super::{
    AudioRequest, HostState, RuntimeConfig, RuntimeError, RuntimeResult, RuntimeStatus,
    selection::Selection, session::Session, transport::Observation, upload_budget::UploadBudget,
};
use crate::{
    contract::{machine::SessionId, voice::VoiceEffect},
    layout::RoamieLayout,
    storage::{LocalStore, ProgressPin, SecretVault, StorageError},
};
use std::sync::Arc;
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

pub(super) type Command = Box<dyn FnOnce(&mut Worker) + Send>;

pub(super) struct Resources {
    pub store: LocalStore,
    pub progress: Option<ProgressPin>,
    pub vault: Arc<dyn SecretVault>,
    pub config: RuntimeConfig,
    pub host: HostState,
    pub pairing_cancelled: sdk::CancelToken,
    pub photo_download_slot: Arc<tokio::sync::Mutex<()>>,
    pub upload_budget: Arc<UploadBudget>,
    pub upload_progress_changed: Arc<tokio::sync::Notify>,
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
    pub selection: Selection,
    pub stopping: bool,
    updates: watch::Sender<RuntimeStatus>,
    idle_at: Option<Instant>,
    pub maintenance_error: Option<RuntimeError>,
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
            progress: store.progress_pin()?,
            store,
            vault,
            photo_download_slot: Arc::default(),
            upload_budget: UploadBudget::new(&config),
            config,
            host,
            audio,
            pairing_cancelled: sdk::CancelToken::new(),
            upload_progress_changed: Arc::default(),
        };
        let maintenance_error = resources.cleanup().err();
        let idle_at = Some(Instant::now() + resources.config.idle_interval);
        Ok(Self {
            resources,
            selection: Selection::Idle,
            stopping: false,
            updates,
            idle_at,
            maintenance_error,
        })
    }

    pub(super) fn with_session<T>(
        &mut self,
        expected: &SessionId,
        action: impl FnOnce(&mut Session, &mut Resources) -> RuntimeResult<T>,
    ) -> RuntimeResult<T> {
        let session = self
            .selection
            .active_mut()
            .filter(|current| &current.id == expected)
            .ok_or(crate::RoamieError::StaleSession)?;
        if let Err(error) = self
            .resources
            .store
            .check_pairing(&session.pairing)
            .map_err(RuntimeError::from)
        {
            if error == RuntimeError::Storage(StorageError::PairingRemoved)
                || error.ends_authentication()
            {
                self.fail(error);
            }
            return Err(error);
        }
        let result = action(session, &mut self.resources);
        // Preserve a lock timeout before drive() sees only a missing working
        // copy. Unrelated read contention leaves a healthy session alone.
        if let Err(error) = result
            && (error == RuntimeError::Storage(StorageError::PairingRemoved)
                || (error == RuntimeError::Storage(StorageError::Busy)
                    && session.stored.chat().is_err()))
        {
            self.fail(error);
        }
        result
    }

    pub(super) fn settle(&mut self) {
        if let Some(active) = self.selection.active_mut()
            && let Err(error) = active.drive(&mut self.resources)
        {
            self.fail(error);
        }
        if let Err(error) = self.refresh_progress() {
            self.maintenance_error = Some(error);
        }
        self.publish_status();
    }

    fn publish_status(&self) {
        let mut status = self.selection.status();
        status.progress = self.resources.progress.as_ref().map(Into::into);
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
        if let Observation::Roster(Ok(activity)) = &event
            && let Some(session) = self.selection.active()
            && let Err(error) = self
                .resources
                .observe_bot_progress(&session.pairing, activity)
        {
            self.maintenance_error = Some(error);
        }
        if let Some(session) = self.selection.active_mut()
            && let Err(error) = session.observe(event, &mut self.resources)
        {
            self.fail(error);
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.retry_deadline().is_some_and(|when| when <= now) {
            // Opening publishes the next deadline or the terminal failure itself.
            let _ = self.reopen_selected();
        } else if let Some(session) = self.selection.active_mut()
            && let Err(error) = session.expire(&mut self.resources, now)
        {
            self.fail(error);
        }
        if self.idle_at.is_some_and(|when| when <= now) {
            if self
                .selection
                .active()
                .is_some_and(|session| !session.idle())
            {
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
                .selection
                .active()
                .and_then(|session| session.deadline(&self.resources.upload_budget))
                .into_iter()
                .chain(self.retry_deadline())
                .chain(self.progress_deadline())
                .chain(self.idle_at)
                .min();
            let transport = self
                .selection
                .active_mut()
                .and_then(|session| session.transport.as_mut());
            tokio::select! {
                // The notification carries no bytes or IDs. Read only the current attempts,
                // without touching SQLite or rescheduling a delivery for every body chunk.
                () = self.resources.upload_progress_changed.notified() => {
                    self.publish_status();
                    continue;
                }
                () = self.resources.upload_budget.released.notified() => {
                    if let Some(session) = self.selection.active_mut() {
                        session.uploads.capacity_released();
                    }
                }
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
