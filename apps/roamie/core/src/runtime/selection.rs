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
    contract::{lifecycle::ApplicationState, machine::SessionId},
    storage::{Pairing, StorageError, VaultError},
};
use tokio::time::Instant;

/// A tap may require several network calls. A newer explicit selection must
/// win while those checks are running, including a restart on the same machine.
pub(super) struct EntrySelection {
    active: Option<SessionId>,
    pairing: Option<Pairing>,
}

impl Worker {
    pub(super) fn entry_selection(&self) -> EntrySelection {
        EntrySelection {
            active: self.selection.active().map(|session| session.id.clone()),
            pairing: self.selection.pairing().cloned(),
        }
    }

    /// Only a terminal response from the authenticated OMS connection may
    /// invalidate a credential. A rejected hint or extension action never does.
    pub(super) fn record_pairing_denial(
        &mut self,
        pairing: &Pairing,
        error: RuntimeError,
    ) -> RuntimeResult<()> {
        let Some(reason) = error.authentication_failure() else {
            return Ok(());
        };
        self.resources.store.check_pairing(pairing)?;
        if self
            .selection
            .active()
            .is_some_and(|session| session.pairing == *pairing)
        {
            self.fail(error);
        } else {
            self.resources.deny_access(pairing, reason)?;
            if self.selection.pairing() == Some(pairing) {
                self.selection = Selection::Failed(error);
            }
        }
        Ok(())
    }

    pub(super) fn open_verified<T>(
        &mut self,
        expected: &EntrySelection,
        pairing: Pairing,
        verification: RuntimeResult<T>,
    ) -> RuntimeResult<(SessionId, T)> {
        self.resources.host.require_online()?;
        let current = self.selection.active();
        if current.map(|session| &session.id) != expected.active.as_ref()
            || self.selection.pairing() != expected.pairing.as_ref()
        {
            return Err(crate::RoamieError::StaleSession.into());
        }
        self.resources.store.check_pairing(&pairing)?;
        let destination = match verification {
            Ok(value) => value,
            Err(error) => {
                self.record_pairing_denial(&pairing, error)?;
                return Err(error);
            }
        };
        if let Some(session) = current
            && session.pairing == pairing
        {
            session
                .stored
                .chat()?
                .environment()
                .require_authenticated()?;
            return Ok((session.id.clone(), destination));
        }
        Ok((self.activate(pairing)?, destination))
    }
}

#[derive(Clone, Copy, Default)]
struct RetryAttempts {
    storage: u32,
    network: u32,
}

#[derive(Default)]
pub(super) struct RecoveryState {
    pub last_error: Option<RuntimeError>,
    pub retry_at: Option<Instant>,
    attempts: RetryAttempts,
}

impl RecoveryState {
    pub(super) fn record(&mut self, error: Option<RuntimeError>, resources: &Resources) {
        self.last_error = error;
        self.retry_at = None;
        // Arm once. A suspension masks the deadline without consuming another
        // attempt or relying on a later network-path notification.
        let Some(failure) = error else { return };
        let attempts = if failure.transient_storage() {
            &mut self.attempts.storage
        } else {
            &mut self.attempts.network
        };
        if let Some(delay) = failure.retry_delay(&resources.config.reconnect, *attempts) {
            *attempts = attempts.saturating_add(1);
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
    /// Identity for local data across transport changes. Resolve it on the worker
    /// in the same command as the read or write. Never use it to select a peer.
    pub(super) fn authenticated_pairing(&self, instance: &str) -> RuntimeResult<&Pairing> {
        let session = self
            .active()
            .filter(|session| session.pairing.instance_id() == instance)
            .ok_or(crate::RoamieError::StaleSession)?;
        session
            .stored
            .chat()?
            .environment()
            .require_authenticated()?;
        Ok(&session.pairing)
    }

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
        self.open_pairing(pairing, RetryAttempts::default())
    }

    fn open_pairing(
        &mut self,
        pairing: Pairing,
        attempts: RetryAttempts,
    ) -> RuntimeResult<SessionId> {
        match Session::open(pairing.clone(), &mut self.resources) {
            Ok(mut session) => {
                // Transport retries rotate the callback generation. Keep verified
                // documents only across a reopen of the same live pairing.
                if let Some(previous) = self.selection.active()
                    && previous.pairing == pairing
                    && previous
                        .stored
                        .chat()
                        .is_ok_and(|chat| chat.environment().require_authenticated().is_ok())
                {
                    session.answers = previous.answers.clone();
                }
                self.deactivate();
                // Opening proves local recovery. Only a successful Data sync
                // can clear retries for an ambiguous network delivery.
                session.recovery.attempts.network = attempts.network;
                let id = session.id.clone();
                self.selection = Selection::Active(Box::new(session));
                Ok(id)
            }
            Err(error) => {
                if error.transient() || error == VaultError::Locked.into() {
                    self.defer_open(pairing, attempts, error);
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

    fn defer_open(&mut self, pairing: Pairing, attempts: RetryAttempts, error: RuntimeError) {
        self.deactivate();
        let mut recovery = RecoveryState {
            attempts,
            ..RecoveryState::default()
        };
        recovery.record(Some(error), &self.resources);
        self.selection = Selection::Pending { pairing, recovery };
    }

    pub(super) fn retry_deadline(&self) -> Option<Instant> {
        let recovery = self.selection.recovery()?;
        let host = self.resources.host;
        let eligible = if recovery.last_error?.transient_storage() {
            host.application == ApplicationState::Foreground
        } else {
            host.can_connect()
        };
        recovery.retry_at.filter(|_| eligible)
    }

    /// Network changes must not bypass a local backoff, exhaustion or unlock gate.
    pub(super) fn resume_network(&mut self) -> RuntimeResult<()> {
        if !self.resources.host.can_connect()
            || self
                .selection
                .last_error()
                .is_some_and(|error| !error.transient_network())
        {
            return Ok(());
        }
        self.reopen_selected()
    }

    pub(super) fn reopen_selected(&mut self) -> RuntimeResult<()> {
        let Some(pairing) = self.selection.pairing().cloned() else {
            return Ok(());
        };
        let attempts = self
            .selection
            .recovery()
            .map_or_else(RetryAttempts::default, |state| state.attempts);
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
        // A timed-out write has already waited on another writer. Keep its
        // original error and back off before restoring the committed queue.
        if error == RuntimeError::Storage(StorageError::Busy) {
            let pairing = active.pairing.clone();
            let attempts = active.recovery.attempts;
            self.defer_open(pairing, attempts, error);
        } else if error.transient() {
            // A revision conflict can read the winning commit immediately.
            let _ = self.reopen_selected();
        } else {
            self.deactivate();
            self.selection = Selection::Failed(error);
        }
    }
}
