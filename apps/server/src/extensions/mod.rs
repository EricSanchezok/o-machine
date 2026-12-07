// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-side [`ExtensionHost`] supervising `<data-dir>/extensions/<id>/` processes, minting
//! ephemeral in-memory least-privilege tokens, enforcing transactional stop-before-swap upgrades
//! with automatic rollback, event-driven `watch` readiness probing, immediate cleanup of temporary
//! upload blobs, deterministic uninstall wipes, and the reserved `"ext"` Control Plane namespace.
//!
//! Strictly preserves runtime `Arc` acyclicity: holds only [`Weak<Gateway>`], never a strong
//! `Arc<Gateway>` or `Arc<Kernel>`.

pub mod fetch;
mod registry;
mod supervisor;

pub use fetch::RemoteBundleFetchPolicy;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use kernel::Clock;
use kernel::gateway::{ControlContext, ControlNamespace, Gateway};
use kernel::store::{BlobStore, SecretStore, StateStore};
use kernel::{KernelError, Result as KernelResult, StoreErrorKind};
use proto::{
    BlobId, ExtensionDetail, ExtensionId, ExtensionInstallRequest, ExtensionInstallResult,
    ExtensionInstallSource, ExtensionRemoveResult, ExtensionRuntimeState, ExtensionSummary, Value,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tracing::{info, warn};

use crate::env::ExtensionHostEnv;
use crate::error::{Result, ServerError};
use crate::extensions::registry::{
    ExtensionDiskRegistry, InstalledExtension, RollbackBackup, StagedBundle,
};
use crate::extensions::supervisor::{
    ExtensionHandle, SupervisorCommand, SupervisorDeps, SupervisorStatus,
    spawn_extension_supervisor,
};

const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const ZERO_UPCALL_STABILITY_WAIT: Duration = Duration::from_secs(1);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(6);

/// Wiring configuration for [`ExtensionHost`].
pub struct ExtensionHostConfig {
    /// Host extension root directory (`<data-dir>/extensions`).
    pub extensions_dir: PathBuf,
    /// Sandboxed agent workspace directory (`<data-dir>/workspace`).
    pub workspace_dir: PathBuf,
    /// Loopback HTTP base URL connecting local extensions back to `oms` (e.g. `"http://127.0.0.1:8080"`).
    pub loopback_endpoint: String,
    /// Sanitized host environment snapshot (safe OS baseline + filtered `pass_env` pool; never `secrets.env`).
    pub env: ExtensionHostEnv,
    /// Anti-SSRF policy governing remote `ExtensionInstallSource::Url` bundle downloads.
    pub fetch_policy: RemoteBundleFetchPolicy,
}

enum ReadinessOutcome {
    Ready,
    Failed(String),
    TimedOut,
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
    fetch_policy: RemoteBundleFetchPolicy,
    op_lock: Mutex<()>,
    handles: RwLock<BTreeMap<ExtensionId, ExtensionHandle>>,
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
            fetch_policy: config.fetch_policy,
            op_lock: Mutex::new(()),
            handles: RwLock::new(BTreeMap::new()),
        })
    }

    /// Loads all installed extensions from `<data-dir>/extensions/` off the Tokio worker pool and
    /// spawns their supervisors.
    pub async fn recover(&self) -> Result<usize> {
        let _guard = self.op_lock.lock().await;
        let disk = self.disk.clone();
        let installed = tokio::task::spawn_blocking(move || {
            disk.reconcile_startup_artifacts()?;
            disk.load_all()
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension recover task panicked: {err}")))??;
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
        let ext_id = parse_extension_id(id)?;
        let gw = self.gateway.upgrade();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = map.get(&ext_id).ok_or_else(|| {
            ServerError::InvalidArgument(format!("extension '{ext_id}' not found"))
        })?;
        let detail = handle
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_detail(gw.as_deref());
        Ok(detail)
    }

    /// Dispatches an [`ExtensionInstallRequest`] from either an uploaded [`BlobStore`] archive or
    /// a server-fetched anti-SSRF HTTPS URL through the unified transactional installer.
    pub async fn install(&self, req: ExtensionInstallRequest) -> Result<ExtensionInstallResult> {
        match req.source {
            ExtensionInstallSource::Blob { blob_id } => {
                self.install_from_blob(
                    &blob_id,
                    req.expected_manifest_sha256,
                    req.enable,
                    req.replace,
                )
                .await
            }
            ExtensionInstallSource::Url {
                url,
                expected_archive_sha256,
            } => {
                self.install_from_url(
                    &url,
                    &expected_archive_sha256,
                    req.expected_manifest_sha256,
                    req.enable,
                    req.replace,
                )
                .await
            }
        }
    }

    /// Downloads a remote `.tar.gz` bundle directly on the server with anti-SSRF & archive SHA-256
    /// verification, then extracts and activates it through the transactional upgrade pipeline.
    pub async fn install_from_url(
        &self,
        url: &str,
        expected_archive_sha256: &str,
        expected_manifest_sha256: Option<String>,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        // Perform network download + archive SHA-256 verification outside `op_lock` so slow
        // registries never block concurrent `ext.list` / `ext.reload` operations.
        let staged_archive =
            fetch::fetch_remote_bundle_to_temp(url, expected_archive_sha256, &self.fetch_policy)
                .await?;

        let now_ms = self.clock.now_ms();
        let _guard = self.op_lock.lock().await;
        let disk = self.disk.clone();
        let staged = tokio::task::spawn_blocking(move || {
            let file = staged_archive.as_file();
            disk.stage_from_tar_gz_reader(file, expected_manifest_sha256.as_deref(), replace)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension stage task panicked: {err}")))??;
        self.install_staged_locked(staged, enable, now_ms).await
    }

    /// Installs or transactionally upgrades an extension from an uploaded `.tar.gz` blob in
    /// [`BlobStore`], enforcing `expected_manifest_sha256` (`C1`), auto-rolling back failed
    /// upgrades, and unconditionally cleaning up the unpinned temporary blob afterward.
    pub async fn install_from_blob(
        &self,
        blob_id: &BlobId,
        expected_manifest_sha256: Option<String>,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        let bytes = self.blobs.get(blob_id).await?.bytes.to_vec();
        let result = self
            .install_tar_gz_bytes(bytes, expected_manifest_sha256, enable, replace)
            .await;
        if let Err(err) = self.blobs.delete_unpinned(blob_id).await {
            warn!(
                blob_id = %blob_id,
                error = %err,
                "failed to clean up temporary extension install blob"
            );
        }
        result
    }

    async fn install_tar_gz_bytes(
        &self,
        bytes: Vec<u8>,
        expected_manifest_sha256: Option<String>,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        let now_ms = self.clock.now_ms();
        let _guard = self.op_lock.lock().await;

        let disk = self.disk.clone();
        let staged = tokio::task::spawn_blocking(move || {
            disk.stage_from_tar_gz(&bytes, expected_manifest_sha256.as_deref(), replace)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension stage task panicked: {err}")))??;
        self.install_staged_locked(staged, enable, now_ms).await
    }

    async fn install_staged_locked(
        &self,
        staged: StagedBundle,
        enable: bool,
        now_ms: i64,
    ) -> Result<ExtensionInstallResult> {
        let id = staged.id.clone();
        let replaced = staged.existed;
        let new_version = staged.manifest.extension.version.clone();
        let has_upcalls = !staged.manifest.permissions.upcalls.is_empty();
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&id.source_id()))
            .unwrap_or(0);

        // Phase 1.5: stop any existing process BEFORE swapping `<id>/bundle/` (Windows-safe & race-free).
        let prev_ctx = self.suspend_existing_if_present(&id).await?;
        let prev_state = prev_ctx.as_ref().map(|(prev, _)| prev.state.clone());

        // Phase 2: atomic swap preserving previous bundle in `.rollback-*`.
        let disk = self.disk.clone();
        let commit_res = tokio::task::spawn_blocking(move || {
            disk.commit_staged_with_backup(staged, enable, now_ms, prev_state)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension swap task panicked: {err}")))?;

        let (installed, rollback_backup) = match commit_res {
            Ok(pair) => pair,
            Err(err) => {
                if let Some((prev_installed, tx)) = prev_ctx {
                    let _ = send_supervisor_command(&id, &tx, |ack| SupervisorCommand::Reload {
                        installed: Box::new(prev_installed),
                        ack,
                    })
                    .await;
                }
                return Err(err);
            }
        };

        // Phase 3: reload existing supervisor or spawn fresh supervisor.
        let target_generation = self
            .activate_handle_locked(installed, prev_ctx.as_ref().map(|(_, tx)| tx))
            .await?;

        if !enable {
            commit_rollback_backup(rollback_backup).await;
            return Ok(ExtensionInstallResult {
                extension: self.summary_for(&id)?,
                replaced,
            });
        }

        // Phase 4: event-driven readiness probe -> commit backup OR auto-rollback upgrade.
        match self
            .wait_for_readiness(&id, prev_epoch, target_generation, has_upcalls)
            .await
        {
            ReadinessOutcome::Ready => {
                commit_rollback_backup(rollback_backup).await;
                Ok(ExtensionInstallResult {
                    extension: self.summary_for(&id)?,
                    replaced,
                })
            }
            failure @ (ReadinessOutcome::Failed(_) | ReadinessOutcome::TimedOut) => {
                if replaced && let Some(backup) = rollback_backup {
                    let reason = self.describe_readiness_failure(&id, failure);
                    let restored_version = self
                        .rollback_failed_upgrade(&id, backup, prev_ctx.as_ref().map(|(_, tx)| tx))
                        .await?;
                    return Err(ServerError::UpgradeRolledBack {
                        id: id.to_string(),
                        failed_version: new_version,
                        restored_version,
                        reason,
                    });
                }
                commit_rollback_backup(rollback_backup).await;
                Ok(ExtensionInstallResult {
                    extension: self.summary_for(&id)?,
                    replaced,
                })
            }
        }
    }

    async fn suspend_existing_if_present(
        &self,
        id: &ExtensionId,
    ) -> Result<Option<(InstalledExtension, mpsc::UnboundedSender<SupervisorCommand>)>> {
        let existing = {
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(id).map(|h| {
                let installed = h
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .installed
                    .clone();
                (installed, h.cmd_tx.clone())
            })
        };
        if let Some((prev_installed, tx)) = existing {
            send_supervisor_command(id, &tx, |ack| SupervisorCommand::Suspend { ack }).await?;
            Ok(Some((prev_installed, tx)))
        } else {
            Ok(None)
        }
    }

    async fn activate_handle_locked(
        &self,
        installed: InstalledExtension,
        existing_tx: Option<&mpsc::UnboundedSender<SupervisorCommand>>,
    ) -> Result<u64> {
        let id = installed.id.clone();
        if let Some(tx) = existing_tx {
            send_supervisor_command(&id, tx, |ack| SupervisorCommand::Reload {
                installed: Box::new(installed),
                ack,
            })
            .await
        } else {
            let enabled = installed.state.enabled;
            let handle = spawn_extension_supervisor(installed, self.deps.clone());
            self.handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, handle);
            Ok(u64::from(enabled))
        }
    }

    async fn rollback_failed_upgrade(
        &self,
        id: &ExtensionId,
        backup: RollbackBackup,
        existing_tx: Option<&mpsc::UnboundedSender<SupervisorCommand>>,
    ) -> Result<String> {
        let tx = match existing_tx {
            Some(tx) => Some(tx.clone()),
            None => self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(id)
                .map(|h| h.cmd_tx.clone()),
        };
        if let Some(tx) = &tx {
            let _ = send_supervisor_command(id, tx, |ack| SupervisorCommand::Suspend { ack }).await;
        }
        let disk = self.disk.clone();
        let restored = tokio::task::spawn_blocking(move || backup.restore(&disk))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension rollback task panicked: {err}"))
            })??;
        let restored_version = restored.manifest.extension.version.clone();
        let restored_enabled = restored.state.enabled;
        let restored_has_upcalls = !restored.manifest.permissions.upcalls.is_empty();
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&id.source_id()))
            .unwrap_or(0);

        let generation = if let Some(tx) = &tx {
            send_supervisor_command(id, tx, |ack| SupervisorCommand::Reload {
                installed: Box::new(restored),
                ack,
            })
            .await?
        } else {
            let handle = spawn_extension_supervisor(restored, self.deps.clone());
            self.handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.clone(), handle);
            u64::from(restored_enabled)
        };
        if restored_enabled {
            let _ = self
                .wait_for_readiness(id, prev_epoch, generation, restored_has_upcalls)
                .await;
        }
        warn!(
            extension_id = %id,
            restored_version = %restored_version,
            "rolled back failed extension upgrade to previous healthy version"
        );
        Ok(restored_version)
    }

    fn describe_readiness_failure(&self, id: &ExtensionId, failure: ReadinessOutcome) -> String {
        let base = match failure {
            ReadinessOutcome::Failed(reason) => reason,
            ReadinessOutcome::TimedOut => format!(
                "timed out waiting {}s for extension readiness handshake",
                CONNECT_WAIT_TIMEOUT.as_secs()
            ),
            ReadinessOutcome::Ready => String::new(),
        };
        let tail = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .and_then(|h| {
                let lines = h
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stderr_tail_snapshot();
                lines.last().cloned()
            });
        match tail {
            Some(line) if !line.is_empty() => format!("{base}; last stderr: {line}"),
            _ => base,
        }
    }

    /// Stops, uninstalls, and deterministically wipes bundle files, `StateStore` (`ext:<id>:*`),
    /// `StaticSlot`s (`ext:<id>:*`), inference limiter windows, and host `SecretStore` namespace.
    pub async fn remove_extension(&self, id: &str) -> Result<ExtensionRemoveResult> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;

        let handle = self
            .handles
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ext_id);
        let had_live = handle.is_some();
        if let Some(handle) = handle {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
        }

        let disk = self.disk.clone();
        let ext_id_disk = ext_id.clone();
        let removed_disk = tokio::task::spawn_blocking(move || disk.remove_dir(&ext_id_disk))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension remove task panicked: {err}"))
            })??;

        let state_prefix = ext_id.state_prefix();
        let slot_prefix = ext_id.slot_prefix();
        let state_entries = self.state.scan_all(&state_prefix).await?;
        let wiped_state_keys = state_entries.len();
        for (key, _) in state_entries {
            self.state.delete(&key).await?;
        }
        let wiped_slots = match self.gateway.upgrade() {
            Some(gw) => {
                gw.clear_extension_runtime_state(&ext_id);
                gw.delete_static_slots_with_prefix(&slot_prefix).await?
            }
            None => 0,
        };
        let wiped_secrets = match &self.secrets {
            Some(store) => store.clear_namespace(ext_id.secret_namespace()).await?,
            None => 0,
        };

        Ok(ExtensionRemoveResult {
            id: ext_id,
            removed: had_live || removed_disk,
            wiped_state_keys,
            wiped_slots,
            wiped_secrets,
        })
    }

    /// Hot-enables or disables an installed extension without removing its files or secrets.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<ExtensionSummary> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;
        let (tx, mut disk_state, has_upcalls) = {
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = map.get(&ext_id).ok_or_else(|| {
                ServerError::InvalidArgument(format!("extension '{ext_id}' not found"))
            })?;
            let snap = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                handle.cmd_tx.clone(),
                snap.installed.state.clone(),
                !snap.installed.manifest.permissions.upcalls.is_empty(),
            )
        };
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&ext_id.source_id()))
            .unwrap_or(0);
        disk_state.enabled = enabled;
        let disk = self.disk.clone();
        let ext_id_disk = ext_id.clone();
        tokio::task::spawn_blocking(move || disk.save_state(&ext_id_disk, &disk_state))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension save_state task panicked: {err}"))
            })??;

        let generation = send_supervisor_command(&ext_id, &tx, |ack| {
            SupervisorCommand::SetEnabled { enabled, ack }
        })
        .await?;
        if enabled {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, generation, has_upcalls)
                .await;
        }
        self.summary_for(&ext_id)
    }

    /// Reloads an installed extension from disk, minting a fresh ephemeral token and resetting backoff.
    pub async fn reload_extension(&self, id: &str) -> Result<ExtensionSummary> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;
        let disk = self.disk.clone();
        let ext_id_disk = ext_id.clone();
        let installed = tokio::task::spawn_blocking(move || disk.load_one(&ext_id_disk))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension reload task panicked: {err}"))
            })??;
        let enabled = installed.state.enabled;
        let has_upcalls = !installed.manifest.permissions.upcalls.is_empty();
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&ext_id.source_id()))
            .unwrap_or(0);
        let tx = {
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(&ext_id).map(|h| h.cmd_tx.clone()).ok_or_else(|| {
                ServerError::InvalidArgument(format!("extension '{ext_id}' not found"))
            })?
        };
        let generation = send_supervisor_command(&ext_id, &tx, |ack| SupervisorCommand::Reload {
            installed: Box::new(installed),
            ack,
        })
        .await?;
        if enabled {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, generation, has_upcalls)
                .await;
        }
        self.summary_for(&ext_id)
    }

    /// Event-driven readiness probe backed by `Gateway::subscribe_extension_sessions` and the
    /// supervisor's `state_rx` `watch` channel (zero polling).
    async fn wait_for_readiness(
        &self,
        id: &ExtensionId,
        prev_epoch: u64,
        target_generation: u64,
        has_upcalls: bool,
    ) -> ReadinessOutcome {
        let Some(mut state_rx) = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|h| h.state_rx.clone())
        else {
            return ReadinessOutcome::Failed("extension handle disappeared".to_owned());
        };

        if !has_upcalls {
            return wait_zero_upcall_stability(&mut state_rx, target_generation).await;
        }

        let Some(gw) = self.gateway.upgrade() else {
            return ReadinessOutcome::Failed("gateway shut down".to_owned());
        };
        let source_id = id.source_id();
        let mut session_rx = gw.subscribe_extension_sessions();
        let deadline = tokio::time::Instant::now() + CONNECT_WAIT_TIMEOUT;

        loop {
            if gw
                .extension_session_epoch(&source_id)
                .is_some_and(|ep| ep > prev_epoch)
            {
                return ReadinessOutcome::Ready;
            }
            if let Some(outcome) = inspect_supervisor_failure(&state_rx, target_generation) {
                return outcome;
            }

            let sleep = tokio::time::sleep_until(deadline);
            tokio::select! {
                biased;
                res = session_rx.changed() => {
                    if res.is_err() {
                        return ReadinessOutcome::Failed("gateway session watch closed".to_owned());
                    }
                }
                res = state_rx.changed() => {
                    if res.is_err() {
                        return ReadinessOutcome::Failed("extension supervisor exited".to_owned());
                    }
                }
                () = sleep => return ReadinessOutcome::TimedOut,
            }
        }
    }

    fn summary_for(&self, id: &ExtensionId) -> Result<ExtensionSummary> {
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

async fn wait_zero_upcall_stability(
    state_rx: &mut watch::Receiver<SupervisorStatus>,
    target_generation: u64,
) -> ReadinessOutcome {
    let deadline = tokio::time::Instant::now() + ZERO_UPCALL_STABILITY_WAIT;
    loop {
        if let Some(outcome) = inspect_supervisor_failure(state_rx, target_generation) {
            return outcome;
        }
        let sleep = tokio::time::sleep_until(deadline);
        tokio::select! {
            biased;
            res = state_rx.changed() => {
                if res.is_err() {
                    return ReadinessOutcome::Failed("extension supervisor exited".to_owned());
                }
            }
            () = sleep => return ReadinessOutcome::Ready,
        }
    }
}

fn inspect_supervisor_failure(
    state_rx: &watch::Receiver<SupervisorStatus>,
    target_generation: u64,
) -> Option<ReadinessOutcome> {
    let status = state_rx.borrow();
    if status.generation < target_generation {
        return None;
    }
    if status.generation > target_generation {
        return Some(ReadinessOutcome::Failed(
            status
                .last_error
                .clone()
                .unwrap_or_else(|| "extension process exited prematurely".to_owned()),
        ));
    }
    match status.state {
        ExtensionRuntimeState::Degraded | ExtensionRuntimeState::Failed => {
            Some(ReadinessOutcome::Failed(
                status
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "extension process exited prematurely".to_owned()),
            ))
        }
        ExtensionRuntimeState::Disabled => {
            Some(ReadinessOutcome::Failed("extension is disabled".to_owned()))
        }
        ExtensionRuntimeState::Starting
        | ExtensionRuntimeState::Running
        | ExtensionRuntimeState::Stopped => None,
    }
}

async fn commit_rollback_backup(backup: Option<RollbackBackup>) {
    if let Some(b) = backup {
        let _ = tokio::task::spawn_blocking(move || b.commit()).await;
    }
}

async fn send_supervisor_command<T>(
    id: &ExtensionId,
    tx: &mpsc::UnboundedSender<SupervisorCommand>,
    build: impl FnOnce(oneshot::Sender<T>) -> SupervisorCommand,
) -> Result<T> {
    let (ack_tx, ack_rx) = oneshot::channel();
    tx.send(build(ack_tx)).map_err(|_| {
        ServerError::Config(format!(
            "supervisor task for extension '{id}' is no longer running"
        ))
    })?;
    match tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err(ServerError::Config(format!(
            "supervisor for extension '{id}' dropped before acknowledging command"
        ))),
        Err(_) => Err(ServerError::Config(format!(
            "timed out waiting for extension '{id}' supervisor acknowledgement after {}s",
            COMMAND_ACK_TIMEOUT.as_secs()
        ))),
    }
}

fn parse_extension_id(raw: &str) -> Result<ExtensionId> {
    ExtensionId::new(raw)
        .map_err(|err| ServerError::InvalidArgument(format!("invalid extension id '{raw}': {err}")))
}

#[derive(Deserialize)]
struct IdPayload {
    id: String,
}

impl ExtensionHost {
    /// Returns the declarative [`proto::ControlServiceSpec`] describing all 7 `ext.*` actions
    /// for public `control.list` introspection.
    #[must_use]
    pub fn control_service_spec() -> proto::ControlServiceSpec {
        use proto::ControlActionSpec;
        proto::ControlServiceSpec::new(proto::EXT_CONTROL_NAMESPACE)
            .with_description("Host extension lifecycle, install, reload, and supervision control")
            .with_actions(vec![
                ControlActionSpec::new("list", "List all installed server-supervised extensions"),
                ControlActionSpec::new(
                    "get",
                    "Inspect manifest, permissions, and runtime status of one extension",
                ),
                ControlActionSpec::new(
                    "install",
                    "Install or upgrade an extension bundle from blob or HTTPS URL",
                ),
                ControlActionSpec::new(
                    "remove",
                    "Stop, uninstall, and wipe state/slots/secrets of an extension",
                ),
                ControlActionSpec::new("enable", "Enable and start an installed extension daemon"),
                ControlActionSpec::new(
                    "disable",
                    "Gracefully stop and disable an installed extension daemon",
                ),
                ControlActionSpec::new(
                    "reload",
                    "Restart an installed extension daemon with a fresh bearer token",
                ),
            ])
    }
}

#[async_trait]
impl ControlNamespace for ExtensionHost {
    async fn handle(
        &self,
        action: &str,
        payload: Value,
        _ctx: ControlContext,
    ) -> KernelResult<Value> {
        match action {
            "list" => Ok(json!({ "extensions": self.list_extensions() })),
            "get" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .get_extension(&req.id)
                    .map_err(|err| map_server_error(action, err))?;
                Ok(json!({ "extension": ext }))
            }
            "install" => {
                let req: ExtensionInstallRequest = decode_payload(action, payload)?;
                let res = self
                    .install(req)
                    .await
                    .map_err(|err| map_server_error(action, err))?;
                to_json_value(res)
            }
            "remove" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let res = self
                    .remove_extension(&req.id)
                    .await
                    .map_err(|err| map_server_error(action, err))?;
                to_json_value(res)
            }
            "enable" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .set_enabled(&req.id, true)
                    .await
                    .map_err(|err| map_server_error(action, err))?;
                Ok(json!({ "extension": ext }))
            }
            "disable" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .set_enabled(&req.id, false)
                    .await
                    .map_err(|err| map_server_error(action, err))?;
                Ok(json!({ "extension": ext }))
            }
            "reload" => {
                let req: IdPayload = decode_payload(action, payload)?;
                let ext = self
                    .reload_extension(&req.id)
                    .await
                    .map_err(|err| map_server_error(action, err))?;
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

fn map_server_error(action: &str, err: ServerError) -> KernelError {
    match err {
        ServerError::Kernel(k) => k,
        ServerError::InvalidArgument(msg) if msg.contains("not found") => {
            KernelError::NotFound(msg)
        }
        ServerError::InvalidArgument(msg) | ServerError::Validation(msg) => {
            KernelError::InvalidArgument(msg)
        }
        other => KernelError::ControlFailed {
            namespace: proto::EXT_CONTROL_NAMESPACE.to_owned(),
            action: action.to_owned(),
            message: other.to_string(),
        },
    }
}
