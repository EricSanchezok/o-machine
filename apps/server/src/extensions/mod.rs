// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-side [`ExtensionHost`] supervising `<data-dir>/extensions/<id>/` processes, minting
//! ephemeral in-memory least-privilege tokens, enforcing deterministic uninstall wipes, and
//! serving the reserved `"ext"` Control Plane namespace (`ext.{list,get,install,remove,enable,disable,reload}`).
//!
//! Strictly preserves runtime `Arc` acyclicity: holds only [`Weak<Gateway>`], never a strong
//! `Arc<Gateway>` or `Arc<Kernel>`.

mod registry;
mod supervisor;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use kernel::Clock;
use kernel::gateway::{ControlNamespace, Gateway};
use kernel::store::{BlobStore, SecretStore, StateStore};
use kernel::{KernelError, Result as KernelResult, StoreErrorKind};
use proto::identity::is_valid_extension_id;
use proto::{
    BlobId, ExtensionDetail, ExtensionInstallResult, ExtensionRemoveResult, ExtensionRuntimeState,
    ExtensionSummary, SourceId, Value,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tracing::info;

use crate::env::ExtensionHostEnv;
use crate::error::{Result, ServerError};
use crate::extensions::registry::ExtensionDiskRegistry;
use crate::extensions::supervisor::{
    ExtensionHandle, SupervisorCommand, SupervisorDeps, spawn_extension_supervisor,
};

const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(6);

/// Wiring configuration for [`ExtensionHost`].
pub struct ExtensionHostConfig {
    /// Host extension root directory (`<data-dir>/extensions`).
    pub extensions_dir: PathBuf,
    /// Sandboxed agent workspace directory (`<data-dir>/workspace`).
    pub workspace_dir: PathBuf,
    /// Loopback HTTP base URL connecting local extensions back to `oms` (e.g. `"http://127.0.0.1:8080"`).
    pub loopback_endpoint: String,
    /// Sanitized host environment snapshot (safe OS baseline + `pass_env` pool; never `secrets.env`).
    pub env: ExtensionHostEnv,
}

/// Host supervisor managing installed out-of-process extensions and serving `ext.*` RPCs.
pub struct ExtensionHost {
    disk: ExtensionDiskRegistry,
    gateway: Weak<Gateway>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    secrets: Option<Arc<dyn SecretStore>>,
    clock: Arc<dyn Clock>,
    deps: SupervisorDeps,
    op_lock: Mutex<()>,
    handles: RwLock<BTreeMap<String, ExtensionHandle>>,
}

impl std::fmt::Debug for ExtensionHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("ExtensionHost")
            .field("extension_count", &count)
            .field("loopback_endpoint", &self.deps.loopback_endpoint)
            .finish_non_exhaustive()
    }
}

impl ExtensionHost {
    /// Creates an [`ExtensionHost`] wired with weak `Gateway` reference and host persistence traits.
    pub fn new(
        gateway: Weak<Gateway>,
        state: Arc<dyn StateStore>,
        blobs: Arc<dyn BlobStore>,
        secrets: Option<Arc<dyn SecretStore>>,
        clock: Arc<dyn Clock>,
        config: ExtensionHostConfig,
    ) -> Result<Self> {
        let disk = ExtensionDiskRegistry::new(config.extensions_dir)?;
        let deps = SupervisorDeps {
            gateway: Weak::clone(&gateway),
            loopback_endpoint: config.loopback_endpoint,
            workspace_dir: config.workspace_dir,
            env: Arc::new(config.env),
        };
        Ok(Self {
            disk,
            gateway,
            state,
            blobs,
            secrets,
            clock,
            deps,
            op_lock: Mutex::new(()),
            handles: RwLock::new(BTreeMap::new()),
        })
    }

    /// Loads all installed extensions from `<data-dir>/extensions/` and spawns supervisors.
    pub async fn recover(&self) -> Result<usize> {
        let _guard = self.op_lock.lock().await;
        let installed = self.disk.load_all()?;
        let count = installed.len();
        for item in installed {
            let id = item.id.clone();
            let handle = spawn_extension_supervisor(item, self.deps.clone());
            let prev = self
                .handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, handle);
            if let Some(old) = prev {
                let _ = old.cmd_tx.send(SupervisorCommand::Shutdown);
                let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, old.task).await;
            }
        }
        info!(extensions = count, "recovered host-supervised extensions");
        Ok(count)
    }

    /// Gracefully stops every supervised extension process group and revokes all ephemeral tokens.
    pub async fn shutdown(&self) {
        let drained: Vec<ExtensionHandle> = {
            let mut map = self
                .handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_values().collect()
        };
        for handle in drained {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
        }
    }

    /// Emergency synchronous teardown for `Drop` paths: signals shutdown and aborts tasks immediately.
    pub fn abort_all(&self) {
        let drained: Vec<ExtensionHandle> = {
            let mut map = self
                .handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_values().collect()
        };
        for handle in drained {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            handle.task.abort();
        }
    }

    /// Lists live operational summaries for all installed extensions sorted by ID.
    #[must_use]
    pub fn list_extensions(&self) -> Vec<ExtensionSummary> {
        let gw = self.gateway.upgrade();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.values()
            .map(|h| {
                h.snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_summary(gw.as_deref())
            })
            .collect()
    }

    /// Returns detailed manifest, permission, and stderr diagnostics for `id`.
    pub fn get_extension(&self, id: &str) -> Result<ExtensionDetail> {
        let gw = self.gateway.upgrade();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = map
            .get(id)
            .ok_or_else(|| ServerError::InvalidArgument(format!("extension '{id}' not found")))?;
        let detail = handle
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_detail(gw.as_deref());
        Ok(detail)
    }

    /// Installs or upgrades an extension from an uploaded `.tar.gz` blob in [`BlobStore`].
    pub async fn install_from_blob(
        &self,
        blob_id: &BlobId,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        let blob = self.blobs.get(blob_id).await?;
        let bytes = blob.bytes.to_vec();
        let now_ms = self.clock.now_ms();
        let _guard = self.op_lock.lock().await;

        let disk = self.disk.clone();
        let (installed, replaced) = tokio::task::spawn_blocking(move || {
            disk.install_from_tar_gz(&bytes, enable, replace, now_ms)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension extract task panicked: {err}")))??;

        self.activate_installed_locked(installed, replaced).await
    }

    /// Installs or upgrades an extension directly from a local bundle directory.
    pub async fn install_from_dir(
        &self,
        src_dir: &Path,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        let src_dir = src_dir.to_path_buf();
        let now_ms = self.clock.now_ms();
        let _guard = self.op_lock.lock().await;

        let disk = self.disk.clone();
        let (installed, replaced) = tokio::task::spawn_blocking(move || {
            disk.install_from_dir(&src_dir, enable, replace, now_ms)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension install task panicked: {err}")))??;

        self.activate_installed_locked(installed, replaced).await
    }

    async fn activate_installed_locked(
        &self,
        installed: registry::InstalledExtension,
        replaced: bool,
    ) -> Result<ExtensionInstallResult> {
        let id = installed.id.clone();
        let enabled = installed.state.enabled;

        let existing_tx = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .map(|h| h.cmd_tx.clone());

        if let Some(tx) = existing_tx {
            let (ack_tx, ack_rx) = oneshot::channel();
            let _ = tx.send(SupervisorCommand::Reload {
                installed: Box::new(installed),
                ack: ack_tx,
            });
            let _ = tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await;
        } else {
            let handle = spawn_extension_supervisor(installed, self.deps.clone());
            self.handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.clone(), handle);
        }

        if enabled {
            self.wait_until_connected_or_failed(&id).await;
        }
        let summary = self.summary_for(&id)?;
        Ok(ExtensionInstallResult {
            extension: summary,
            replaced,
        })
    }

    /// Stops, uninstalls, and deterministically wipes bundle files, `StateStore` (`ext:<id>:*`),
    /// `StaticSlot`s (`ext:<id>:*`), and host `SecretStore` namespace `<id>`.
    pub async fn remove_extension(&self, id: &str) -> Result<ExtensionRemoveResult> {
        if !is_valid_extension_id(id) {
            return Err(ServerError::InvalidArgument(format!(
                "invalid extension id '{id}'"
            )));
        }
        let _guard = self.op_lock.lock().await;

        let handle = self
            .handles
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let had_live = handle.is_some();
        if let Some(handle) = handle {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
        }

        let removed_disk = self.disk.remove_dir(id)?;

        // Deterministically wipe all host-managed state, prompt slots, and secrets for `id`.
        let prefix = format!("ext:{id}:");
        let state_entries = self.state.scan_all(&prefix).await?;
        let wiped_state_keys = state_entries.len();
        for (key, _) in state_entries {
            self.state.delete(&key).await?;
        }
        let wiped_slots = match self.gateway.upgrade() {
            Some(gw) => gw.delete_static_slots_with_prefix(&prefix).await?,
            None => 0,
        };
        let wiped_secrets = match &self.secrets {
            Some(store) => store.clear_namespace(id).await?,
            None => 0,
        };

        Ok(ExtensionRemoveResult {
            id: id.to_owned(),
            removed: had_live || removed_disk,
            wiped_state_keys,
            wiped_slots,
            wiped_secrets,
        })
    }

    /// Hot-enables or disables an installed extension without removing its files or secrets.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<ExtensionSummary> {
        let _guard = self.op_lock.lock().await;
        let (tx, mut disk_state) = {
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = map.get(id).ok_or_else(|| {
                ServerError::InvalidArgument(format!("extension '{id}' not found"))
            })?;
            let state = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .installed
                .state
                .clone();
            (handle.cmd_tx.clone(), state)
        };
        disk_state.enabled = enabled;
        self.disk.save_state(id, &disk_state)?;

        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::SetEnabled {
            enabled,
            ack: ack_tx,
        });
        let _ = tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await;
        if enabled {
            self.wait_until_connected_or_failed(id).await;
        }
        self.summary_for(id)
    }

    /// Reloads an installed extension from disk, minting a fresh ephemeral token and resetting backoff.
    pub async fn reload_extension(&self, id: &str) -> Result<ExtensionSummary> {
        let _guard = self.op_lock.lock().await;
        let installed = self.disk.load_one(id)?;
        let enabled = installed.state.enabled;
        let tx = {
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(id).map(|h| h.cmd_tx.clone()).ok_or_else(|| {
                ServerError::InvalidArgument(format!("extension '{id}' not found"))
            })?
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::Reload {
            installed: Box::new(installed),
            ack: ack_tx,
        });
        let _ = tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await;
        if enabled {
            self.wait_until_connected_or_failed(id).await;
        }
        self.summary_for(id)
    }

    async fn wait_until_connected_or_failed(&self, id: &str) {
        let Ok(source_id) = SourceId::new(format!("ext:{id}")) else {
            return;
        };
        let deadline = tokio::time::Instant::now() + CONNECT_WAIT_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if let Some(gw) = self.gateway.upgrade()
                && gw.extension_session_epoch(&source_id).is_some()
            {
                return;
            }
            let terminal = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(id)
                .is_some_and(|h| {
                    matches!(
                        h.snapshot
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .state,
                        ExtensionRuntimeState::Failed | ExtensionRuntimeState::Disabled
                    )
                });
            if terminal {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn summary_for(&self, id: &str) -> Result<ExtensionSummary> {
        let gw = self.gateway.upgrade();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = map
            .get(id)
            .ok_or_else(|| ServerError::InvalidArgument(format!("extension '{id}' not found")))?;
        let summary = handle
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_summary(gw.as_deref());
        Ok(summary)
    }
}

#[derive(Deserialize)]
struct IdPayload {
    id: String,
}

#[derive(Deserialize)]
struct InstallPayload {
    blob_id: BlobId,
    #[serde(default = "default_true")]
    enable: bool,
    #[serde(default)]
    replace: bool,
}

const fn default_true() -> bool {
    true
}

#[async_trait]
impl ControlNamespace for ExtensionHost {
    async fn handle(&self, action: &str, payload: Value) -> KernelResult<Value> {
        match action {
            "list" => Ok(json!({ "extensions": self.list_extensions() })),
            "get" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self.get_extension(&req.id).map_err(map_server_error)?;
                Ok(json!({ "extension": ext }))
            }
            "install" => {
                let req: InstallPayload = decode_payload(action, payload)?;
                let res = self
                    .install_from_blob(&req.blob_id, req.enable, req.replace)
                    .await
                    .map_err(map_server_error)?;
                to_json_value(res)
            }
            "remove" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let res = self
                    .remove_extension(&req.id)
                    .await
                    .map_err(map_server_error)?;
                to_json_value(res)
            }
            "enable" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .set_enabled(&req.id, true)
                    .await
                    .map_err(map_server_error)?;
                Ok(json!({ "extension": ext }))
            }
            "disable" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .set_enabled(&req.id, false)
                    .await
                    .map_err(map_server_error)?;
                Ok(json!({ "extension": ext }))
            }
            "reload" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .reload_extension(&req.id)
                    .await
                    .map_err(map_server_error)?;
                Ok(json!({ "extension": ext }))
            }
            other => Err(KernelError::InvalidArgument(format!(
                "unknown ext control action '{other}'"
            ))),
        }
    }
}

fn decode_payload<T: serde::de::DeserializeOwned>(action: &str, payload: Value) -> KernelResult<T> {
    serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid 'ext.{action}' payload: {err}"))
    })
}

fn to_json_value<T: serde::Serialize>(val: T) -> KernelResult<Value> {
    serde_json::to_value(val).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize ext response failed: {err}"),
        )
    })
}

fn map_server_error(err: ServerError) -> KernelError {
    match err {
        ServerError::Kernel(k) => k,
        ServerError::InvalidArgument(msg) if msg.contains("not found") => {
            KernelError::NotFound(msg)
        }
        ServerError::InvalidArgument(msg) | ServerError::Validation(msg) => {
            KernelError::InvalidArgument(msg)
        }
        other => KernelError::CapabilityFailed(other.to_string()),
    }
}
