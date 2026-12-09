// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lock-free live configuration handle ([`LiveExtensionConfig`]) and single-worker monotonic
//! coalescing synchronizer (`ConfigSyncWorker`) pulling `"ext.config.self"` on initial registration,
//! reconnect reconciliation, and `ExtensionEvent::ConfigChanged` notifications.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gateway::{CancelToken, GatewayError, OMachineClient, Result};
use proto::ExtensionConfigSnapshot;
use tokio::sync::watch;

use super::ExtensionHandler;

/// Cloneable, lock-free handle exposing the extension's latest host-managed declarative
/// configuration snapshot (including decrypted secrets scoped exclusively to this extension).
#[derive(Clone)]
pub struct LiveExtensionConfig {
    omachine: OMachineClient,
    tx: Arc<watch::Sender<Arc<ExtensionConfigSnapshot>>>,
}

impl std::fmt::Debug for LiveExtensionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cur = self.tx.borrow();
        f.debug_struct("LiveExtensionConfig")
            .field("extension_id", &cur.extension_id)
            .field("schema_version", &cur.schema_version)
            .field("revision", &cur.revision)
            .finish_non_exhaustive()
    }
}

impl LiveExtensionConfig {
    pub(super) fn new(omachine: OMachineClient, initial: ExtensionConfigSnapshot) -> Self {
        let (tx, _rx) = watch::channel(Arc::new(initial));
        Self {
            omachine,
            tx: Arc::new(tx),
        }
    }

    /// Returns the latest cached [`ExtensionConfigSnapshot`] in `O(1)` without awaiting I/O.
    #[inline]
    #[must_use]
    pub fn current(&self) -> Arc<ExtensionConfigSnapshot> {
        Arc::clone(&self.tx.borrow())
    }

    /// Returns the monotonic revision of the currently cached configuration snapshot.
    #[inline]
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.tx.borrow().revision
    }

    /// Subscribes to live configuration updates via a Tokio [`watch::Receiver`].
    #[inline]
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Arc<ExtensionConfigSnapshot>> {
        self.tx.subscribe()
    }

    /// Actively pulls `"ext.config.self"` from the server, monotonically updates the cache, and
    /// returns the latest [`ExtensionConfigSnapshot`].
    pub async fn refresh(&self) -> Result<Arc<ExtensionConfigSnapshot>> {
        let fetched = self.omachine.extensions().self_config().await?;
        let _ = self.apply_if_newer(fetched);
        Ok(self.current())
    }

    pub(super) fn apply_if_newer(
        &self,
        snapshot: ExtensionConfigSnapshot,
    ) -> Option<Arc<ExtensionConfigSnapshot>> {
        let mut updated: Option<Arc<ExtensionConfigSnapshot>> = None;
        self.tx.send_if_modified(|cur| {
            let is_initial_load = cur.extension_id.is_empty() && !snapshot.extension_id.is_empty();
            let is_newer = snapshot.revision > cur.revision;
            if is_initial_load || is_newer {
                let arc = Arc::new(snapshot);
                updated = Some(Arc::clone(&arc));
                *cur = arc;
                true
            } else {
                false
            }
        });
        updated
    }
}

/// Single background worker serializing `"ext.config.self"` refreshes and `on_config_changed`
/// callbacks with automatic burst coalescing and strict monotonic revision ordering.
pub(super) struct ConfigSyncWorker {
    seq: AtomicU64,
    trigger_tx: Option<watch::Sender<u64>>,
    task: tokio::task::JoinHandle<()>,
}

impl ConfigSyncWorker {
    pub(super) fn spawn<H: ExtensionHandler>(
        handler: &Arc<H>,
        omachine: &OMachineClient,
        live: &LiveExtensionConfig,
        cancel: &CancelToken,
    ) -> Self {
        let (trigger_tx, trigger_rx) = watch::channel(0_u64);
        let task = tokio::spawn(run_config_sync_worker(
            trigger_rx,
            Arc::clone(handler),
            omachine.clone(),
            live.clone(),
            cancel.clone(),
        ));
        Self {
            seq: AtomicU64::new(0),
            trigger_tx: Some(trigger_tx),
            task,
        }
    }

    /// Schedules a coalesced `"ext.config.self"` reconciliation pull.
    pub(super) fn request_sync(&self) {
        if let Some(tx) = &self.trigger_tx {
            let next = self.seq.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            let _ = tx.send(next);
        }
    }

    pub(super) async fn shutdown(mut self) {
        drop(self.trigger_tx.take());
        let _ = self.task.await;
    }
}

async fn run_config_sync_worker<H: ExtensionHandler>(
    mut trigger_rx: watch::Receiver<u64>,
    handler: Arc<H>,
    omachine: OMachineClient,
    live: LiveExtensionConfig,
    cancel: CancelToken,
) {
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let Some(changed) = cancel.run_until_cancelled(trigger_rx.changed()).await else {
            break;
        };
        if changed.is_err() {
            break;
        }
        let _ = *trigger_rx.borrow_and_update();
        if cancel.is_cancelled() {
            break;
        }

        let Some(fetch_res) = cancel
            .run_until_cancelled(omachine.extensions().self_config())
            .await
        else {
            break;
        };
        match fetch_res {
            Ok(snapshot) => {
                if let Some(updated) = live.apply_if_newer(snapshot) {
                    let h = Arc::clone(&handler);
                    if let Err(err) = tokio::spawn(async move {
                        h.on_config_changed(updated).await;
                    })
                    .await
                    {
                        tracing::error!(error = %err, "extension on_config_changed handler panicked");
                    }
                }
            }
            Err(GatewayError::NotFound(_)) => {
                // External/unmanaged sidecar (e.g. Docker Compose `--external-extension`) without
                // a host-supervised manifest entry.
                tracing::debug!("host-managed extension config not available for external sidecar");
            }
            Err(GatewayError::Control { ref code, .. })
                if code == "invalid_argument" || code == "not_found" =>
            {
                // Bare kernel without ExtensionHost or unmanaged sidecar without manifest config.
                tracing::debug!(code = %code, "host-managed extension config not available");
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to sync host-managed extension config");
            }
        }
    }
}
