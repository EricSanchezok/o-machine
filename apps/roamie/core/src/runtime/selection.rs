// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A selection can outlive its working copy. Only an open session has a callback generation.

use super::{
    RuntimeError, RuntimeResult, RuntimeStatus,
    session::Session,
    worker::{Resources, Worker},
};
use crate::{
    contract::machine::SessionId,
    storage::{Pairing, StorageError, VaultError},
};
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct RecoveryState {
    pub last_error: Option<RuntimeError>,
    pub retry_at: Option<Instant>,
    attempts: u32,
}

impl RecoveryState {
    pub(super) fn record(&mut self, error: Option<RuntimeError>, resources: &Resources) {
        self.last_error = error;
        self.retry_at = None;
        if resources.host.can_connect()
            && let Some(delay) = error
                .and_then(|failure| failure.retry_delay(&resources.config.reconnect, self.attempts))
        {
            self.attempts = self.attempts.saturating_add(1);
            self.retry_at = Some(Instant::now() + delay);
        }
    }
}

#[derive(Default)]
pub(super) enum Selection {
    #[default]
    Idle,
    Pending {
        pairing: Pairing,
        recovery: RecoveryState,
    },
    Active(Box<Session>),
    Failed(RuntimeError),
}

impl Selection {
    pub(super) fn active(&self) -> Option<&Session> {
        match self {
            Self::Active(session) => Some(session),
            _ => None,
        }
    }

    pub(super) fn active_mut(&mut self) -> Option<&mut Session> {
        match self {
            Self::Active(session) => Some(session),
            _ => None,
        }
    }

    pub(super) fn pairing(&self) -> Option<&Pairing> {
        match self {
            Self::Pending { pairing, .. } => Some(pairing),
            Self::Active(session) => Some(&session.pairing),
            _ => None,
        }
    }

    fn recovery(&self) -> Option<&RecoveryState> {
        match self {
            Self::Pending { recovery, .. } => Some(recovery),
            Self::Active(session) => Some(&session.recovery),
            _ => None,
        }
    }

    pub(super) fn last_error(&self) -> Option<RuntimeError> {
        match self {
            Self::Failed(error) => Some(*error),
            _ => self.recovery()?.last_error,
        }
    }

    pub(super) fn status(&self) -> RuntimeStatus {
        self.active()
            .and_then(|session| session.status().ok())
            .unwrap_or_else(|| RuntimeStatus {
                last_error: self.last_error(),
                ..RuntimeStatus::default()
            })
    }
}

impl Worker {
    pub(super) fn deactivate(&mut self) {
        if let Selection::Active(mut session) = std::mem::take(&mut self.selection) {
            session.stop(&self.resources);
        }
    }

    pub(super) fn activate(&mut self, pairing: Pairing) -> RuntimeResult<SessionId> {
        // A new selection cancels an older deferred activation, even if the new
        // profile cannot be opened. Invalid input leaves a healthy session intact.
        if matches!(self.selection, Selection::Pending { .. }) {
            self.deactivate();
        }
        self.open_pairing(pairing, 0)
    }

    fn open_pairing(&mut self, pairing: Pairing, attempts: u32) -> RuntimeResult<SessionId> {
        match Session::open(pairing.clone(), &mut self.resources) {
            Ok(mut session) => {
                self.deactivate();
                session.recovery.attempts = attempts;
                let id = session.id.clone();
                self.selection = Selection::Active(Box::new(session));
                Ok(id)
            }
            Err(error) => {
                if error.transient() || error == VaultError::Locked.into() {
                    self.deactivate();
                    let mut recovery = RecoveryState {
                        attempts,
                        ..RecoveryState::default()
                    };
                    recovery.record(Some(error), &self.resources);
                    self.selection = Selection::Pending { pairing, recovery };
                } else if self.selection.pairing() == Some(&pairing)
                    || self.selection.active().is_none()
                {
                    self.deactivate();
                    self.selection = Selection::Failed(error);
                }
                Err(error)
            }
        }
    }

    pub(super) fn retry_deadline(&self) -> Option<Instant> {
        if self.resources.host.can_connect() {
            self.selection.recovery()?.retry_at
        } else {
            None
        }
    }

    pub(super) fn resume(&mut self) -> RuntimeResult<()> {
        if !self.resources.host.can_connect()
            || self
                .selection
                .last_error()
                .is_some_and(|error| !error.transient())
        {
            return Ok(());
        }
        self.reopen_selected()
    }

    pub(super) fn reopen_selected(&mut self) -> RuntimeResult<()> {
        let Some(pairing) = self.selection.pairing().cloned() else {
            return Ok(());
        };
        let attempts = self.selection.recovery().map_or(0, |state| state.attempts);
        self.open_pairing(pairing, attempts).map(|_| ())
    }

    pub(super) fn fail(&mut self, error: RuntimeError) {
        let Some(active) = self.selection.active_mut() else {
            return;
        };
        if error != RuntimeError::Storage(StorageError::PairingRemoved)
            && active.disconnect(&mut self.resources, Some(error)).is_ok()
        {
            return;
        }
        // A failed transaction may consume the working copy. Restore committed
        // state immediately. A second local failure retains its own wake condition.
        if error.transient() {
            let _ = self.reopen_selected();
        } else {
            self.deactivate();
            self.selection = Selection::Failed(error);
        }
    }
}
