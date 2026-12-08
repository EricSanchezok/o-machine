// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Epoch-scoped in-flight remote call table ([`PendingCallTable`]) and unified RAII cancellation
//! guard ([`PendingCallGuard`]) shared symmetrically across `RemoteCapability`, `RemoteHook`,
//! and `RemoteControlNamespace`.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use proto::hook::HookOutput;
use proto::wire::ExtensionServerFrame;
use proto::{CapabilityOutput, SourceId, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::cancel::{CancelToken, Heartbeat};
use crate::error::{KernelError, Result};

/// Generic in-flight remote call entry bound strictly to `(source_id, epoch)`.
pub(super) struct PendingEntry<T> {
    pub(super) source_id: SourceId,
    pub(super) epoch: u64,
    pub(super) heartbeat: Option<Heartbeat>,
    pub(super) tx: oneshot::Sender<Result<T>>,
}

/// Thread-safe map of in-flight remote calls indexed by `call_id`, enforcing exact
/// `(source_id, epoch)` ownership on completion, progress updates, and disconnect teardown.
pub(super) struct PendingCallTable<T> {
    entries: RwLock<HashMap<String, PendingEntry<T>>>,
}

impl<T> Default for PendingCallTable<T> {
    fn default() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }
}

impl<T> PendingCallTable<T> {
    pub(super) fn insert(&self, call_id: String, entry: PendingEntry<T>) {
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(call_id, entry);
    }

    pub(super) fn remove_unconditional(&self, call_id: &str) -> Option<PendingEntry<T>> {
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(call_id)
    }

    /// Removes and returns the entry iff it belongs to `(source_id, epoch)`.
    pub(super) fn take_for_epoch(
        &self,
        source_id: &SourceId,
        epoch: u64,
        call_id: &str,
    ) -> Option<PendingEntry<T>> {
        let mut map = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = map
            .get(call_id)
            .is_some_and(|e| &e.source_id == source_id && e.epoch == epoch);
        if matches { map.remove(call_id) } else { None }
    }

    /// Touches the entry's [`Heartbeat`] iff it belongs to `(source_id, epoch)` and permits heartbeats.
    pub(super) fn touch_heartbeat(&self, source_id: &SourceId, epoch: u64, call_id: &str) -> bool {
        let map = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get(call_id) else {
            return false;
        };
        if &entry.source_id != source_id || entry.epoch != epoch {
            return false;
        }
        if let Some(hb) = &entry.heartbeat {
            hb.touch();
            true
        } else {
            false
        }
    }

    /// Drains and fails every in-flight entry owned by `(source_id, epoch)` with
    /// [`KernelError::ExtensionDisconnected`].
    pub(super) fn fail_epoch(&self, source_id: &SourceId, epoch: u64) {
        let drained: Vec<(String, PendingEntry<T>)> = {
            let mut map = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, e)| &e.source_id == source_id && e.epoch == epoch)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| map.remove(&k).map(|v| (k, v)))
                .collect()
        };
        for (call_id, entry) in drained {
            let _ = entry.tx.send(Err(KernelError::ExtensionDisconnected {
                source_id: source_id.clone(),
                call_id,
            }));
        }
    }
}

/// Unified RAII drop guard removing an abandoned pending call and emitting a best-effort cancel frame.
pub(super) struct PendingCallGuard<T> {
    table: Option<Arc<PendingCallTable<T>>>,
    cancel_tx: Option<mpsc::Sender<ExtensionServerFrame>>,
    make_cancel: fn(String) -> ExtensionServerFrame,
    call_id: String,
}

impl<T> PendingCallGuard<T> {
    pub(super) fn new(
        table: Arc<PendingCallTable<T>>,
        cancel_tx: Option<mpsc::Sender<ExtensionServerFrame>>,
        make_cancel: fn(String) -> ExtensionServerFrame,
        call_id: String,
    ) -> Self {
        Self {
            table: Some(table),
            cancel_tx,
            make_cancel,
            call_id,
        }
    }

    pub(super) fn suppress_cancel(&mut self) {
        self.cancel_tx = None;
    }

    pub(super) fn disarm(&mut self) {
        self.table = None;
        self.cancel_tx = None;
    }
}

impl<T> Drop for PendingCallGuard<T> {
    fn drop(&mut self) {
        if let Some(table) = self.table.take()
            && table.remove_unconditional(&self.call_id).is_some()
            && let Some(tx) = self.cancel_tx.take()
        {
            let _ = tx.try_send((self.make_cancel)(self.call_id.clone()));
        }
    }
}

/// Active in-flight remote Control Plane call chain metadata indexed by `call_id`.
#[derive(Debug, Clone)]
pub(crate) struct ActiveControlFrame {
    pub(crate) target_source: SourceId,
    pub(crate) epoch: u64,
    pub(crate) hop: u8,
    pub(crate) chain: Vec<SourceId>,
    pub(crate) cancel: CancelToken,
    pub(crate) deadline: Instant,
    pub(crate) parent_signal_id: Option<String>,
}

/// Shared bank of the three symmetric pending call tables plus active Control call-chain tracking
/// for `ExtensionPlane`.
#[derive(Default)]
pub(super) struct PendingExtensionCalls {
    pub(super) capabilities: Arc<PendingCallTable<CapabilityOutput>>,
    pub(super) hooks: Arc<PendingCallTable<HookOutput>>,
    pub(super) controls: Arc<PendingCallTable<(bool, Value)>>,
    pub(super) control_frames: Arc<RwLock<HashMap<String, ActiveControlFrame>>>,
}

impl PendingExtensionCalls {
    pub(super) fn fail_epoch(&self, source_id: &SourceId, epoch: u64) {
        self.capabilities.fail_epoch(source_id, epoch);
        self.hooks.fail_epoch(source_id, epoch);
        self.controls.fail_epoch(source_id, epoch);
        self.control_frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, f| !(&f.target_source == source_id && f.epoch == epoch));
    }

    pub(crate) fn lookup_control_frame(&self, call_id: &str) -> Option<ActiveControlFrame> {
        self.control_frames
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(call_id)
            .cloned()
    }
}

/// RAII drop guard removing an [`ActiveControlFrame`] when a remote Control call finishes or aborts.
pub(super) struct ActiveControlFrameGuard {
    frames: Arc<RwLock<HashMap<String, ActiveControlFrame>>>,
    call_id: String,
}

impl ActiveControlFrameGuard {
    pub(super) fn insert(
        frames: Arc<RwLock<HashMap<String, ActiveControlFrame>>>,
        call_id: String,
        frame: ActiveControlFrame,
    ) -> Self {
        frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(call_id.clone(), frame);
        Self { frames, call_id }
    }
}

impl Drop for ActiveControlFrameGuard {
    fn drop(&mut self) {
        self.frames
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.call_id);
    }
}
