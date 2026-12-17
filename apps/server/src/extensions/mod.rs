// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-side [`ExtensionHost`] supervising `<data-dir>/extensions/<id>/` processes, minting
//! ephemeral in-memory least-privilege tokens, enforcing Ed25519 trust policy & anti-silent
//! permission escalation gates, coordinating topological boot & `NeedsDependencies` event-driven
//! wakeups, capturing 4-in-1 cold-state `CoW` snapshots (`bundle/` + `data/` + `StateStore` + meta)
//! for automatic & manual rollback, maintaining `<data-dir>/extensions/extensions.lock`, and
//! implementing [`ExtensionSupervisor`] attached to `kernel::gateway::Gateway`.
//!
//! Strictly preserves runtime `Arc` acyclicity: holds only [`Weak<Gateway>`], never a strong
//! `Arc<Gateway>` or `Arc<Kernel>`.

mod config_store;
pub mod fetch;
mod registry;
mod supervisor;
mod trust;

pub use fetch::RemoteBundleFetchPolicy;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use kernel::Clock;
use kernel::gateway::{ControlContext, ExtensionSupervisor, Gateway};
use kernel::signal::SignalBus;
use kernel::store::{BlobStore, SecretStore, StateStore};
use kernel::{KernelError, Result as KernelResult};
use proto::signal::{RuntimeChangeKind, Signal};
use proto::wire::EXTENSION_API_LEVEL;
use proto::{
    ConfigApplyAction, ConfigSuggestionSource, ContractId, EXTENSION_LOCKFILE_SCHEMA_VERSION,
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSchema,
    ExtensionConfigSnapshot, ExtensionConfigTestResult, ExtensionConfigView,
    ExtensionDependencyGraph, ExtensionDependencyGraphView, ExtensionDependencyNode,
    ExtensionDetail, ExtensionId, ExtensionInstallRequest, ExtensionInstallResult,
    ExtensionInstallSource, ExtensionLockfile, ExtensionPermissions, ExtensionRemoveResult,
    ExtensionRollbackResult, ExtensionRuntimeState, ExtensionSummary, ExtensionTrustAddRequest,
    ExtensionTrustPolicy, ExtensionTrustStore, LockedExtensionEntry, PermissionDiff,
    TrustedKeyRecord, Value, compare_semver, current_platform_target,
};
use serde_json::json;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::env::ExtensionHostEnv;
use crate::error::{Result, ServerError};
use crate::extensions::config_store::{ConfigReadiness, ExtensionConfigStore};
use crate::extensions::registry::{
    CommitStagedParams, ExtensionDiskRegistry, InstalledExtension, RollbackSnapshot, StagedBundle,
};
use crate::extensions::supervisor::{
    ExtensionHandle, SupervisorCommand, SupervisorDeps, SupervisorStatus,
    spawn_extension_supervisor,
};
use crate::extensions::trust::{ExtensionTrustManager, VerifiedSignatureMeta};
use crate::layout::EXTENSION_TRUST_FILE_NAME;

const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
/// Stability grace window for zero-upcall extensions that never open `WS /v1/extension`.
/// Sized above first-launch OS executable verification latency (e.g. macOS AMFI/XProtect scans
/// on freshly extracted bundles) so immediate crashes are reliably caught and rolled back.
const ZERO_UPCALL_STABILITY_WAIT: Duration = Duration::from_millis(4_000);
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
    /// Cryptographic supply-chain signature policy (`Strict` or `Enforced`).
    pub trust_policy: ExtensionTrustPolicy,
    /// Maximum private `data/` bytes snapshotted before upgrade (`OMACHINE_EXT_MAX_SNAPSHOT_MB`).
    pub max_snapshot_bytes: u64,
    /// Canonical `ExtensionId`s already reserved by external sidecars (`[[extensions.external]]` /
    /// `--external-extension`), preventing colliding local installs that would contend on `ext:<id>`.
    pub reserved_external_ids: BTreeSet<ExtensionId>,
}

enum ReadinessOutcome {
    Ready,
    Failed(String),
    TimedOut,
}

enum AcquiredBundle {
    Blob(Vec<u8>),
    RemoteFile(tempfile::NamedTempFile),
}

/// Host supervisor managing installed out-of-process extensions behind [`ExtensionSupervisor`].
pub struct ExtensionHost {
    disk: ExtensionDiskRegistry,
    trust: ExtensionTrustManager,
    max_snapshot_bytes: u64,
    gateway: Weak<Gateway>,
    signals: Arc<RwLock<Weak<SignalBus>>>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    secrets: Option<Arc<dyn SecretStore>>,
    config_store: ExtensionConfigStore,
    clock: Arc<dyn Clock>,
    deps: SupervisorDeps,
    fetch_policy: RemoteBundleFetchPolicy,
    reserved_external_ids: BTreeSet<ExtensionId>,
    op_lock: Mutex<()>,
    handles: Arc<RwLock<BTreeMap<ExtensionId, ExtensionHandle>>>,
    dep_watcher: RwLock<Option<JoinHandle<()>>>,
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
        let trust_path = config.extensions_dir.join(EXTENSION_TRUST_FILE_NAME);
        let disk = ExtensionDiskRegistry::new(config.extensions_dir)?;
        let trust = ExtensionTrustManager::load(trust_path, config.trust_policy)?;
        let deps = SupervisorDeps {
            gateway: Weak::clone(&gateway),
            loopback_endpoint: config.loopback_endpoint,
            workspace_dir: config.workspace_dir,
            env: Arc::new(config.env),
        };
        let config_store =
            ExtensionConfigStore::new(Arc::clone(&state), secrets.clone(), Arc::clone(&clock));
        Ok(Self {
            disk,
            trust,
            max_snapshot_bytes: config.max_snapshot_bytes,
            gateway,
            signals: Arc::new(RwLock::new(Weak::new())),
            state,
            blobs,
            secrets,
            config_store,
            clock,
            deps,
            fetch_policy: config.fetch_policy,
            reserved_external_ids: config.reserved_external_ids,
            op_lock: Mutex::new(()),
            handles: Arc::new(RwLock::new(BTreeMap::new())),
            dep_watcher: RwLock::new(None),
        })
    }

    /// Attaches a weak [`SignalBus`] handle so lifecycle & config changes emit
    /// `Signal::RuntimeChanged { kind: RuntimeChangeKind::Extensions }` without `Arc` cycles.
    pub fn attach_signals(&self, signals: Weak<SignalBus>) {
        *self
            .signals
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = signals;
    }

    fn emit_extensions_changed(&self) {
        emit_extensions_changed_via(&self.signals);
    }

    /// Recovers interrupted 4-in-1 upgrade snapshots (`bundle/` + `data/` + `StateStore` + meta),
    /// loads all installed extensions in deterministic topological dependency order, starts the
    /// event-driven `NeedsDependencies` wakeup watcher, and persists `extensions.lock`.
    pub async fn recover(&self) -> Result<usize> {
        let _guard = self.op_lock.lock().await;
        let disk = self.disk.clone();
        let (recovered_states, installed) = tokio::task::spawn_blocking(move || {
            let states = disk.reconcile_startup_artifacts()?;
            let items = disk.load_all()?;
            Ok::<_, ServerError>((states, items))
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension recover task panicked: {err}")))??;

        for recovered in recovered_states {
            self.restore_extension_state_keys(&recovered.id, &recovered.state_entries)
                .await?;
        }

        // Subscribe to gateway extension session updates BEFORE spawning so early connections
        // cannot slip past the dependency wakeup watcher.
        let initial_session_rx = self
            .gateway
            .upgrade()
            .map(|gw| gw.subscribe_extension_sessions());

        let ordered = order_installed_topologically(installed, self.gateway.upgrade().as_deref());
        let count = ordered.len();

        for item in ordered {
            let id = item.id.clone();
            let readiness = self
                .config_store
                .evaluate_readiness(&id, &item.manifest.config)
                .await?;
            let missing_dependencies = self.compute_boot_missing_deps_for_item(&item);
            let handle = spawn_extension_supervisor(
                item,
                &readiness,
                missing_dependencies,
                self.deps.clone(),
            );
            let prev = self
                .handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, handle);
            if let Some(old) = prev {
                shutdown_extension_handle(old).await;
            }
        }

        self.start_dependency_watcher_with(initial_session_rx);
        self.sync_lockfile_locked().await;
        info!(extensions = count, "recovered host-supervised extensions");
        Ok(count)
    }

    /// Gracefully stops the dependency watcher and every supervised extension process group.
    pub async fn shutdown(&self) {
        if let Some(watcher) = self
            .dep_watcher
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            watcher.abort();
        }
        let drained: Vec<ExtensionHandle> = {
            let mut map = self
                .handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_values().collect()
        };
        for handle in &drained {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
        }
        let mut joins = tokio::task::JoinSet::new();
        for handle in drained {
            joins.spawn(async move {
                let mut task = handle.task;
                if tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                    let _ = task.await;
                }
            });
        }
        while joins.join_next().await.is_some() {}
    }

    /// Emergency synchronous teardown for `Drop` paths: aborts the watcher and all supervisors.
    pub fn abort_all(&self) {
        if let Some(watcher) = self
            .dep_watcher
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            watcher.abort();
        }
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

    /// Computes the live [`ExtensionDependencyGraphView`] across supervised extensions and
    /// external peers.
    #[must_use]
    pub fn dependency_graph_view(&self) -> ExtensionDependencyGraphView {
        self.build_dependency_graph().to_view()
    }

    /// Generates the authoritative reproducible [`ExtensionLockfile`] for all supervised extensions.
    #[must_use]
    pub fn build_lockfile(&self) -> ExtensionLockfile {
        let platform = current_platform_target();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let extensions: Vec<LockedExtensionEntry> = map
            .values()
            .map(|h| {
                let snap = h
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let inst = &snap.installed;
                LockedExtensionEntry {
                    id: inst.id.clone(),
                    package: inst.manifest.extension.package.clone(),
                    version: inst.manifest.extension.version.clone(),
                    enabled: inst.state.enabled,
                    platform: platform.clone(),
                    source_url: inst.state.source_url.clone(),
                    archive_sha256: inst.state.archive_sha256.clone(),
                    manifest_sha256: inst.state.manifest_sha256.clone(),
                    key_id: inst.state.key_id.clone(),
                    signature: inst.state.signature.clone(),
                    provides: inst.manifest.contracts.provides.clone(),
                    requires: inst.manifest.contracts.requires.clone(),
                    optional: inst.manifest.contracts.optional.clone(),
                }
            })
            .collect();
        ExtensionLockfile {
            schema_version: EXTENSION_LOCKFILE_SCHEMA_VERSION,
            generated_at_ms: self.clock.now_ms(),
            api_level: EXTENSION_API_LEVEL,
            platform,
            extensions,
        }
    }

    /// Lists all trusted Ed25519 keys and persisted registry sequence watermarks.
    #[must_use]
    pub fn trust_list(&self) -> ExtensionTrustStore {
        self.trust.snapshot()
    }

    /// Adds or updates a trusted Ed25519 verifying key in `<data-dir>/extensions/trust.json`.
    pub async fn trust_add(&self, req: ExtensionTrustAddRequest) -> Result<TrustedKeyRecord> {
        let _guard = self.op_lock.lock().await;
        let now_ms = self.clock.now_ms();
        self.trust.add_key(req, now_ms)
    }

    /// Removes a trusted Ed25519 key by `key_id` from `<data-dir>/extensions/trust.json`.
    pub async fn trust_remove(&self, key_id: &str) -> Result<bool> {
        let _guard = self.op_lock.lock().await;
        self.trust.remove_key(key_id)
    }

    /// Monotonically advances a verified `registry.json` anti-rollback sequence watermark in
    /// `<data-dir>/extensions/trust.json`.
    pub async fn trust_record_watermark(&self, registry_url: &str, sequence: u64) -> Result<u64> {
        let _guard = self.op_lock.lock().await;
        self.trust
            .advance_registry_watermark(registry_url, sequence)
    }

    /// Unified transactional installer for both uploaded [`BlobStore`] bundles and server-fetched
    /// anti-SSRF HTTPS URLs. Unconditionally cleans up unpinned temporary upload blobs on exit.
    pub async fn install(&self, req: ExtensionInstallRequest) -> Result<ExtensionInstallResult> {
        let blob_cleanup = match &req.source {
            ExtensionInstallSource::Blob { blob_id } => Some(blob_id.clone()),
            ExtensionInstallSource::Url { .. } => None,
        };
        let result = self.install_inner(req).await;
        if let Some(blob_id) = blob_cleanup
            && let Err(err) = self.blobs.delete_unpinned(&blob_id).await
        {
            warn!(
                blob_id = %blob_id,
                error = %err,
                "failed to clean up temporary extension install blob"
            );
        }
        result
    }

    async fn install_inner(&self, req: ExtensionInstallRequest) -> Result<ExtensionInstallResult> {
        let (acquired, is_remote, source_url) = self.acquire_bundle_source(&req.source).await?;
        let now_ms = self.clock.now_ms();
        let _guard = self.op_lock.lock().await;
        self.ensure_dependency_watcher_started();

        let staged = self.stage_acquired_bundle(acquired, &req).await?;
        let sig_meta = self.verify_staged_install(&staged, &req, is_remote)?;
        self.commit_and_activate_staged(staged, &req, sig_meta, source_url, now_ms)
            .await
    }

    async fn acquire_bundle_source(
        &self,
        source: &ExtensionInstallSource,
    ) -> Result<(AcquiredBundle, bool, Option<String>)> {
        match source {
            ExtensionInstallSource::Blob { blob_id } => {
                let bytes = self.blobs.get(blob_id).await?.bytes.to_vec();
                Ok((AcquiredBundle::Blob(bytes), false, None))
            }
            ExtensionInstallSource::Url {
                url,
                expected_archive_sha256,
            } => {
                let archive = fetch::fetch_remote_bundle_to_temp(
                    url,
                    expected_archive_sha256,
                    &self.fetch_policy,
                )
                .await?;
                Ok((AcquiredBundle::RemoteFile(archive), true, Some(url.clone())))
            }
        }
    }

    async fn stage_acquired_bundle(
        &self,
        acquired: AcquiredBundle,
        req: &ExtensionInstallRequest,
    ) -> Result<StagedBundle> {
        let disk = self.disk.clone();
        let requested_id = req.id.clone();
        let expected_manifest_sha = req.expected_manifest_sha256.clone();
        tokio::task::spawn_blocking(move || match acquired {
            AcquiredBundle::Blob(bytes) => disk.stage_from_tar_gz_reader(
                Cursor::new(bytes),
                requested_id.as_ref(),
                expected_manifest_sha.as_deref(),
            ),
            AcquiredBundle::RemoteFile(archive) => disk.stage_from_tar_gz_reader(
                archive.as_file(),
                requested_id.as_ref(),
                expected_manifest_sha.as_deref(),
            ),
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension stage task panicked: {err}")))?
    }

    async fn commit_and_activate_staged(
        &self,
        staged: StagedBundle,
        req: &ExtensionInstallRequest,
        sig_meta: VerifiedSignatureMeta,
        source_url: Option<String>,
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

        let prev_ctx = self.suspend_existing_if_present(&id).await?;
        let prev_state = prev_ctx.as_ref().map(|(prev, _)| prev.state.clone());
        let prev_version = prev_ctx
            .as_ref()
            .map(|(prev, _)| prev.manifest.extension.version.clone());
        let prev_state_entries = if replaced {
            self.state.scan_all(&id.state_prefix()).await?
        } else {
            Vec::new()
        };

        let disk = self.disk.clone();
        let commit_params = CommitStagedParams {
            enable: req.enable,
            now_ms,
            source_url,
            key_id: sig_meta.key_id,
            signature: sig_meta.signature,
            prev_state,
            prev_version,
            prev_state_entries,
            max_snapshot_bytes: self.max_snapshot_bytes,
            skip_data_snapshot: req.skip_data_snapshot,
        };
        let commit_res = tokio::task::spawn_blocking(move || {
            disk.commit_staged_with_snapshot(staged, commit_params)
        })
        .await
        .map_err(|err| ServerError::Config(format!("extension swap task panicked: {err}")))?;

        let (installed, rollback_snapshot) = match commit_res {
            Ok(pair) => pair,
            Err(err) => {
                if let Some((prev_installed, tx)) = prev_ctx {
                    let prev_readiness = self
                        .config_store
                        .evaluate_readiness(&id, &prev_installed.manifest.config)
                        .await
                        .unwrap_or_default();
                    let prev_missing_deps =
                        self.compute_boot_missing_deps_for_item(&prev_installed);
                    let _ = send_supervisor_command(&id, &tx, |ack| SupervisorCommand::Reload {
                        installed: Box::new(prev_installed),
                        readiness: prev_readiness,
                        missing_dependencies: prev_missing_deps,
                        ack,
                    })
                    .await;
                }
                return Err(err);
            }
        };

        let readiness = self
            .config_store
            .evaluate_readiness(&id, &installed.manifest.config)
            .await?;
        let config_ready = readiness.ready;
        let missing_dependencies = self.compute_boot_missing_deps_for_item(&installed);
        let deps_ready = missing_dependencies.is_empty();

        let target_generation = self
            .activate_handle_locked(
                installed,
                readiness,
                missing_dependencies,
                prev_ctx.as_ref().map(|(_, tx)| tx),
            )
            .await?;
        self.sync_lockfile_locked().await;

        if !req.enable || !config_ready || !deps_ready {
            self.promote_rollback_to_last_good(&id, rollback_snapshot)
                .await;
            self.emit_extensions_changed();
            return Ok(ExtensionInstallResult {
                extension: self.summary_for(&id)?,
                replaced,
            });
        }

        self.finalize_readiness_or_rollback(
            &id,
            &new_version,
            replaced,
            prev_epoch,
            target_generation,
            has_upcalls,
            rollback_snapshot,
            prev_ctx.as_ref().map(|(_, tx)| tx),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_readiness_or_rollback(
        &self,
        id: &ExtensionId,
        new_version: &str,
        replaced: bool,
        prev_epoch: u64,
        target_generation: u64,
        has_upcalls: bool,
        rollback_snapshot: Option<RollbackSnapshot>,
        existing_tx: Option<&mpsc::UnboundedSender<SupervisorCommand>>,
    ) -> Result<ExtensionInstallResult> {
        match self
            .wait_for_readiness(id, prev_epoch, target_generation, has_upcalls)
            .await
        {
            ReadinessOutcome::Ready => {
                self.promote_rollback_to_last_good(id, rollback_snapshot)
                    .await;
                reconcile_waiting_dependencies_from(
                    &self.handles,
                    self.gateway.upgrade().as_deref(),
                    &self.signals,
                )
                .await;
                self.emit_extensions_changed();
                Ok(ExtensionInstallResult {
                    extension: self.summary_for(id)?,
                    replaced,
                })
            }
            failure @ (ReadinessOutcome::Failed(_) | ReadinessOutcome::TimedOut) => {
                if replaced && let Some(snapshot) = rollback_snapshot {
                    let reason = self.describe_readiness_failure(id, failure);
                    let restored_version = self
                        .rollback_failed_upgrade(id, snapshot, existing_tx)
                        .await?;
                    self.sync_lockfile_locked().await;
                    reconcile_waiting_dependencies_from(
                        &self.handles,
                        self.gateway.upgrade().as_deref(),
                        &self.signals,
                    )
                    .await;
                    self.emit_extensions_changed();
                    return Err(ServerError::UpgradeRolledBack {
                        id: id.to_string(),
                        failed_version: new_version.to_owned(),
                        restored_version,
                        reason,
                    });
                }
                self.promote_rollback_to_last_good(id, rollback_snapshot)
                    .await;
                self.emit_extensions_changed();
                Ok(ExtensionInstallResult {
                    extension: self.summary_for(id)?,
                    replaced,
                })
            }
        }
    }

    /// Unified pre-commit security, compatibility, dependency, and upgrade policy gate.
    fn verify_staged_install(
        &self,
        staged: &StagedBundle,
        req: &ExtensionInstallRequest,
        is_remote: bool,
    ) -> Result<VerifiedSignatureMeta> {
        let id = &staged.id;
        staged
            .manifest
            .validate_host_compatibility()
            .map_err(ServerError::Validation)?;
        let sig_meta = self.trust.verify_staged_bundle(
            &staged.manifest,
            &staged.archive_sha256,
            &staged.manifest_sha256,
            staged.embedded_signature.as_ref(),
            req,
            is_remote,
        )?;
        if self.reserved_external_ids.contains(id) {
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' is already reserved by an external sidecar ([[extensions.external]] / --external-extension); remove the external binding or mount with --as <distinct-id>"
            )));
        }
        if staged.existed && !req.replace {
            return Err(ServerError::InvalidArgument(format!(
                "extension '{id}' is already installed; pass replace=true (--replace) to upgrade or --as <id> for a separate instance"
            )));
        }

        let new_perms = staged
            .manifest
            .bind_permissions(id)
            .map_err(ServerError::Validation)?;
        let existing_installed =
            self.check_namespace_collisions_and_load_existing(id, &new_perms)?;
        if let Some(prev) = &existing_installed {
            self.verify_upgrade_guards(id, prev, staged, &new_perms, req)?;
        }
        self.verify_candidate_dependency_graph(staged, req)?;
        Ok(sig_meta)
    }

    fn check_namespace_collisions_and_load_existing(
        &self,
        id: &ExtensionId,
        new_perms: &ExtensionPermissions,
    ) -> Result<Option<InstalledExtension>> {
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (other_id, handle) in map.iter() {
            if other_id == id {
                continue;
            }
            let other_snap = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Ok(other_perms) = other_snap.installed.manifest.bind_permissions(other_id) {
                for ns in &new_perms.control_provide {
                    if other_perms.control_provide.contains(ns) {
                        return Err(ServerError::Validation(format!(
                            "control namespace '{ns}' for '{id}' collides with installed extension '{other_id}'"
                        )));
                    }
                }
                for sig_ns in &new_perms.signal_emit {
                    if other_perms.signal_emit.contains(sig_ns) {
                        return Err(ServerError::Validation(format!(
                            "signal namespace '{sig_ns}' for '{id}' collides with installed extension '{other_id}'"
                        )));
                    }
                }
            }
        }
        Ok(map.get(id).map(|h| {
            h.snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .installed
                .clone()
        }))
    }

    fn verify_upgrade_guards(
        &self,
        id: &ExtensionId,
        prev: &InstalledExtension,
        staged: &StagedBundle,
        new_perms: &ExtensionPermissions,
        req: &ExtensionInstallRequest,
    ) -> Result<()> {
        let prev_pkg = &prev.manifest.extension.package;
        let next_pkg = &staged.manifest.extension.package;
        if prev_pkg != next_pkg && !req.replace_package {
            return Err(ServerError::Validation(format!(
                "refusing to replace extension '{id}' package '{prev_pkg}' with different package '{next_pkg}'; pass replace_package=true (--replace-package) to override"
            )));
        }
        if prev_pkg == next_pkg
            && compare_semver(
                &staged.manifest.extension.version,
                &prev.manifest.extension.version,
            ) == Ordering::Less
            && !req.allow_downgrade
        {
            return Err(ServerError::Validation(format!(
                "refusing to downgrade extension '{id}' ({prev_pkg}) from v{} to v{}; pass allow_downgrade=true (--allow-downgrade) or use `om ext rollback {id}`",
                prev.manifest.extension.version, staged.manifest.extension.version
            )));
        }
        let prev_perms = prev
            .manifest
            .bind_permissions(id)
            .unwrap_or_else(|_| ExtensionPermissions::minimal(id.clone()));
        let diff = PermissionDiff::compute(
            &prev_perms,
            &prev.manifest.runtime.pass_env,
            new_perms,
            &staged.manifest.runtime.pass_env,
        );
        if diff.has_escalation() {
            if !req.approve_permissions {
                return Err(ServerError::Validation(format!(
                    "upgrade of '{id}' requests elevated permissions ({}); re-run with approve_permissions=true (--approve-permissions) and expected_manifest_sha256='{}'",
                    diff.escalation_summary().join("; "),
                    staged.manifest_sha256
                )));
            }
            let pinned = req
                .expected_manifest_sha256
                .as_deref()
                .is_some_and(|e| e.trim().eq_ignore_ascii_case(&staged.manifest_sha256));
            if !pinned {
                return Err(ServerError::Validation(format!(
                    "approve_permissions=true requires matching expected_manifest_sha256='{}' to bind permission approval to the reviewed manifest",
                    staged.manifest_sha256
                )));
            }
        }
        if !req.force {
            let current_graph = self.build_dependency_graph();
            let broken = current_graph
                .reverse_dependents_if_provides_changed(id, &staged.manifest.contracts.provides);
            if !broken.is_empty() {
                return Err(ServerError::Validation(format!(
                    "upgrading '{id}' would break enabled dependent extensions ({}); pass force=true (--force) to proceed anyway",
                    format_broken_dependents(&broken)
                )));
            }
        }
        Ok(())
    }

    fn verify_candidate_dependency_graph(
        &self,
        staged: &StagedBundle,
        req: &ExtensionInstallRequest,
    ) -> Result<()> {
        if !req.enable {
            return Ok(());
        }
        let id = &staged.id;
        let mut candidate_graph = self.build_dependency_graph();
        candidate_graph.upsert(ExtensionDependencyNode {
            id: id.clone(),
            package: Some(staged.manifest.extension.package.clone()),
            enabled: true,
            running: false,
            provides: staged.manifest.contracts.provides.clone(),
            requires: staged.manifest.contracts.requires.clone(),
            optional: staged.manifest.contracts.optional.clone(),
        });
        if let Some(cycle) = candidate_graph.detect_cycle() {
            return Err(ServerError::Validation(format!(
                "dependency cycle detected involving '{id}': {}",
                format_cycle(&cycle)
            )));
        }
        if !req.allow_missing_deps {
            let missing = candidate_graph.unsatisfied_requires(id, false);
            if !missing.is_empty() {
                let missing_str = missing
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let hints = format_recommended_provider_hints(
                    &missing,
                    &staged.manifest.contracts.recommended_providers,
                );
                return Err(ServerError::Validation(format!(
                    "extension '{id}' requires unsatisfied contracts: {missing_str}{hints} (install providers first or pass allow_missing_deps=true / --allow-missing-deps)"
                )));
            }
        }
        Ok(())
    }

    /// Manually rolls back a supervised extension to its committed `.last-good/` 4-in-1 cold-state
    /// snapshot (`bundle/` + `data/` + `StateStore["ext:<id>:*"]` + metadata).
    pub async fn rollback_extension(
        &self,
        id: &str,
        force: bool,
    ) -> Result<ExtensionRollbackResult> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;

        let (tx, current_version) = {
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
                snap.installed.manifest.extension.version.clone(),
            )
        };

        let disk = self.disk.clone();
        let ext_id_inspect = ext_id.clone();
        let (target_manifest, _journal) =
            tokio::task::spawn_blocking(move || disk.inspect_last_good(&ext_id_inspect))
                .await
                .map_err(|err| {
                    ServerError::Config(format!("extension rollback inspect panicked: {err}"))
                })??;
        target_manifest
            .validate_host_compatibility()
            .map_err(ServerError::Validation)?;

        if !force {
            let graph = self.build_dependency_graph();
            let broken = graph.reverse_dependents_if_provides_changed(
                &ext_id,
                &target_manifest.contracts.provides,
            );
            if !broken.is_empty() {
                return Err(ServerError::Validation(format!(
                    "rolling back '{ext_id}' to v{} would break enabled dependent extensions ({}); pass force=true (--force) to proceed anyway",
                    target_manifest.extension.version,
                    format_broken_dependents(&broken)
                )));
            }
        }

        // Quiesce active process strictly before restoring disk + StateStore.
        send_supervisor_command(&ext_id, &tx, |ack| SupervisorCommand::Suspend { ack }).await?;

        let disk = self.disk.clone();
        let ext_id_restore = ext_id.clone();
        let restored = tokio::task::spawn_blocking(move || disk.restore_last_good(&ext_id_restore))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension rollback task panicked: {err}"))
            })??;

        let restored_state_keys = self
            .restore_extension_state_keys(&ext_id, &restored.state_entries)
            .await?;
        let restored_version = restored.installed.manifest.extension.version.clone();
        let restored_enabled = restored.installed.state.enabled;
        let restored_has_upcalls = !restored.installed.manifest.permissions.upcalls.is_empty();
        let restored_readiness = self
            .config_store
            .evaluate_readiness(&ext_id, &restored.installed.manifest.config)
            .await?;
        let restored_ready = restored_readiness.ready;
        let restored_missing_deps = self.compute_boot_missing_deps_for_item(&restored.installed);
        let restored_deps_ready = restored_missing_deps.is_empty();
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&ext_id.source_id()))
            .unwrap_or(0);

        let generation = send_supervisor_command(&ext_id, &tx, |ack| SupervisorCommand::Reload {
            installed: Box::new(restored.installed),
            readiness: restored_readiness,
            missing_dependencies: restored_missing_deps,
            ack,
        })
        .await?;

        if restored_enabled && restored_ready && restored_deps_ready {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, generation, restored_has_upcalls)
                .await;
        }
        self.sync_lockfile_locked().await;
        reconcile_waiting_dependencies_from(
            &self.handles,
            self.gateway.upgrade().as_deref(),
            &self.signals,
        )
        .await;
        self.emit_extensions_changed();

        Ok(ExtensionRollbackResult {
            extension: self.summary_for(&ext_id)?,
            previous_version: current_version,
            restored_version,
            restored_data: restored.journal.data_included,
            restored_state_keys,
        })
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
        readiness: ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
        existing_tx: Option<&mpsc::UnboundedSender<SupervisorCommand>>,
    ) -> Result<u64> {
        let id = installed.id.clone();
        let will_spawn =
            installed.state.enabled && readiness.ready && missing_dependencies.is_empty();
        if let Some(tx) = existing_tx {
            send_supervisor_command(&id, tx, |ack| SupervisorCommand::Reload {
                installed: Box::new(installed),
                readiness,
                missing_dependencies,
                ack,
            })
            .await
        } else {
            let handle = spawn_extension_supervisor(
                installed,
                &readiness,
                missing_dependencies,
                self.deps.clone(),
            );
            self.handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, handle);
            Ok(u64::from(will_spawn))
        }
    }

    async fn promote_rollback_to_last_good(
        &self,
        id: &ExtensionId,
        snapshot: Option<RollbackSnapshot>,
    ) {
        let Some(snap) = snapshot else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || snap.commit_to_last_good()).await;
        let tx = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|h| h.cmd_tx.clone());
        if let Some(tx) = tx {
            let _ = tx.send(SupervisorCommand::SetRollbackAvailable { available: true });
        }
    }

    async fn rollback_failed_upgrade(
        &self,
        id: &ExtensionId,
        snapshot: RollbackSnapshot,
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
        let restored = tokio::task::spawn_blocking(move || snapshot.restore(&disk))
            .await
            .map_err(|err| {
                ServerError::Config(format!("extension rollback task panicked: {err}"))
            })??;
        let _ = self
            .restore_extension_state_keys(id, &restored.state_entries)
            .await?;

        let restored_version = restored.installed.manifest.extension.version.clone();
        let restored_enabled = restored.installed.state.enabled;
        let restored_has_upcalls = !restored.installed.manifest.permissions.upcalls.is_empty();
        let restored_readiness = self
            .config_store
            .evaluate_readiness(id, &restored.installed.manifest.config)
            .await?;
        let restored_ready = restored_readiness.ready;
        let restored_missing_deps = self.compute_boot_missing_deps_for_item(&restored.installed);
        let restored_deps_ready = restored_missing_deps.is_empty();
        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&id.source_id()))
            .unwrap_or(0);

        let generation = if let Some(tx) = &tx {
            send_supervisor_command(id, tx, |ack| SupervisorCommand::Reload {
                installed: Box::new(restored.installed),
                readiness: restored_readiness,
                missing_dependencies: restored_missing_deps,
                ack,
            })
            .await?
        } else {
            let handle = spawn_extension_supervisor(
                restored.installed,
                &restored_readiness,
                restored_missing_deps,
                self.deps.clone(),
            );
            self.handles
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.clone(), handle);
            u64::from(restored_enabled && restored_ready && restored_deps_ready)
        };
        if restored_enabled && restored_ready && restored_deps_ready {
            let _ = self
                .wait_for_readiness(id, prev_epoch, generation, restored_has_upcalls)
                .await;
        }
        warn!(
            extension_id = %id,
            restored_version = %restored_version,
            restored_data = restored.journal.data_included,
            restored_state_keys = restored.state_entries.len(),
            "rolled back failed extension upgrade to previous 4-in-1 healthy state"
        );
        Ok(restored_version)
    }

    async fn restore_extension_state_keys(
        &self,
        id: &ExtensionId,
        entries: &[(String, Value)],
    ) -> Result<usize> {
        let prefix = id.state_prefix();
        let current = self.state.scan_all(&prefix).await?;
        for (key, _) in current {
            self.state.delete(&key).await?;
        }
        let mut restored = 0_usize;
        for (key, value) in entries {
            if key.starts_with(&prefix) {
                self.state.set(key, value.clone()).await?;
                restored = restored.saturating_add(1);
            }
        }
        Ok(restored)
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
    ///
    /// Refuses removal when another enabled extension hard-requires a contract solely provided by
    /// `id` unless `force == true`.
    pub async fn remove_extension(&self, id: &str, force: bool) -> Result<ExtensionRemoveResult> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;

        if !force {
            let graph = self.build_dependency_graph();
            let broken = graph.reverse_dependents_if_removed(&ext_id);
            if !broken.is_empty() {
                return Err(ServerError::Validation(format!(
                    "cannot remove '{ext_id}': required by enabled extensions ({}); pass force=true (--force) to remove anyway",
                    format_broken_dependents(&broken)
                )));
            }
        }

        let handle = self
            .handles
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ext_id);
        let had_live = handle.is_some();
        if let Some(handle) = handle {
            shutdown_extension_handle(handle).await;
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
        let mut wiped_state_keys = state_entries.len();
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
        let mut wiped_secrets = match &self.secrets {
            Some(store) => store.clear_namespace(ext_id.secret_namespace()).await?,
            None => 0,
        };
        let (wiped_cfg_state, wiped_cfg_secrets) = self.config_store.wipe(&ext_id).await?;
        wiped_state_keys = wiped_state_keys.saturating_add(wiped_cfg_state);
        wiped_secrets = wiped_secrets.saturating_add(wiped_cfg_secrets);
        if had_live || removed_disk || wiped_cfg_state > 0 || wiped_cfg_secrets > 0 {
            self.sync_lockfile_locked().await;
            self.emit_extensions_changed();
        }

        Ok(ExtensionRemoveResult {
            id: ext_id,
            removed: had_live || removed_disk,
            wiped_state_keys,
            wiped_slots,
            wiped_secrets,
        })
    }

    /// Hot-enables or disables an installed extension without removing its files or secrets.
    ///
    /// Disabling refuses when another enabled extension hard-requires a contract solely provided by
    /// `id` unless `force == true`. Enabling checks for cycles and computes live dependency readiness.
    pub async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        force: bool,
    ) -> Result<ExtensionSummary> {
        let ext_id = parse_extension_id(id)?;
        let _guard = self.op_lock.lock().await;

        let (tx, mut disk_state, installed_clone, has_upcalls) = {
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
                snap.installed.clone(),
                !snap.installed.manifest.permissions.upcalls.is_empty(),
            )
        };

        if !enabled && !force {
            let graph = self.build_dependency_graph();
            let broken = graph.reverse_dependents_if_removed(&ext_id);
            if !broken.is_empty() {
                return Err(ServerError::Validation(format!(
                    "cannot disable '{ext_id}': required by enabled extensions ({}); pass force=true (--force) to disable anyway",
                    format_broken_dependents(&broken)
                )));
            }
        }
        if enabled {
            let mut candidate = self.build_dependency_graph();
            candidate.upsert(ExtensionDependencyNode {
                id: ext_id.clone(),
                package: Some(installed_clone.manifest.extension.package.clone()),
                enabled: true,
                running: false,
                provides: installed_clone.manifest.contracts.provides.clone(),
                requires: installed_clone.manifest.contracts.requires.clone(),
                optional: installed_clone.manifest.contracts.optional.clone(),
            });
            if let Some(cycle) = candidate.detect_cycle() {
                return Err(ServerError::Validation(format!(
                    "enabling '{ext_id}' would create a dependency cycle: {}",
                    format_cycle(&cycle)
                )));
            }
        }

        let readiness = self
            .config_store
            .evaluate_readiness(&ext_id, &installed_clone.manifest.config)
            .await?;
        let config_ready = readiness.ready;
        let missing_dependencies = if enabled {
            self.compute_boot_missing_deps_for_item(&installed_clone)
        } else {
            Vec::new()
        };
        let deps_ready = missing_dependencies.is_empty();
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

        let generation =
            send_supervisor_command(&ext_id, &tx, |ack| SupervisorCommand::SetEnabled {
                enabled,
                readiness,
                missing_dependencies,
                ack,
            })
            .await?;
        if enabled && config_ready && deps_ready {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, generation, has_upcalls)
                .await;
        }
        self.sync_lockfile_locked().await;
        if enabled {
            reconcile_waiting_dependencies_from(
                &self.handles,
                self.gateway.upgrade().as_deref(),
                &self.signals,
            )
            .await;
        }
        self.emit_extensions_changed();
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
        let readiness = self
            .config_store
            .evaluate_readiness(&ext_id, &installed.manifest.config)
            .await?;
        let config_ready = readiness.ready;
        let missing_dependencies = self.compute_boot_missing_deps_for_item(&installed);
        let deps_ready = missing_dependencies.is_empty();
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
            readiness,
            missing_dependencies,
            ack,
        })
        .await?;
        if enabled && config_ready && deps_ready {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, generation, has_upcalls)
                .await;
        }
        reconcile_waiting_dependencies_from(
            &self.handles,
            self.gateway.upgrade().as_deref(),
            &self.signals,
        )
        .await;
        self.emit_extensions_changed();
        self.summary_for(&ext_id)
    }

    /// Returns the redacted operator configuration view for an installed extension (`"ext.config.get"`).
    pub async fn get_extension_config(&self, id: &str) -> Result<ExtensionConfigView> {
        let ext_id = parse_extension_id(id)?;
        let schema = self.config_schema_for(&ext_id)?;
        let sources = self.resolve_suggestion_sources(&schema);
        self.config_store
            .build_view(&ext_id, &schema, sources)
            .await
    }

    /// Atomically applies a Delta Patch to an extension's host-managed configuration and
    /// reconciles its runtime lifecycle (`NeedsConfig`, hot push, or restart).
    pub async fn patch_extension_config(
        &self,
        req: ExtensionConfigPatchRequest,
    ) -> Result<ExtensionConfigPatchResult> {
        let ext_id = req.id.clone();
        let _guard = self.op_lock.lock().await;
        let (tx, schema, has_upcalls) = {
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
                snap.installed.manifest.config.clone(),
                !snap.installed.manifest.permissions.upcalls.is_empty(),
            )
        };
        let sources = self.resolve_suggestion_sources(&schema);
        let (view, readiness, changed) = self
            .config_store
            .apply_patch(&ext_id, &schema, &req, sources)
            .await?;

        if !changed {
            return Ok(ExtensionConfigPatchResult {
                config: view,
                extension: self.summary_for(&ext_id)?,
                applied: ConfigApplyAction::NoOp,
            });
        }

        let prev_epoch = self
            .gateway
            .upgrade()
            .and_then(|gw| gw.extension_session_epoch(&ext_id.source_id()))
            .unwrap_or(0);
        let reconcile =
            send_supervisor_command(&ext_id, &tx, |ack| SupervisorCommand::ConfigReconciled {
                readiness,
                reload: schema.reload,
                ack,
            })
            .await?;

        if matches!(
            reconcile.applied,
            ConfigApplyAction::Started | ConfigApplyAction::Restarted
        ) {
            let _ = self
                .wait_for_readiness(&ext_id, prev_epoch, reconcile.generation, has_upcalls)
                .await;
            reconcile_waiting_dependencies_from(
                &self.handles,
                self.gateway.upgrade().as_deref(),
                &self.signals,
            )
            .await;
        }
        self.emit_extensions_changed();
        Ok(ExtensionConfigPatchResult {
            config: view,
            extension: self.summary_for(&ext_id)?,
            applied: reconcile.applied,
        })
    }

    /// Returns the decrypted runtime configuration snapshot exclusively for `id` (`"ext.config.self"`).
    pub async fn self_extension_config(&self, id: &ExtensionId) -> Result<ExtensionConfigSnapshot> {
        let schema = self.config_schema_for(id)?;
        self.config_store.build_runtime_snapshot(id, &schema).await
    }

    /// Runs an extension's declared `config.test_action` (`$self.<action>` resolved against the
    /// concrete mounted `ExtensionId`) outside `op_lock` (`"ext.config.test"`).
    pub async fn test_extension_config(
        &self,
        id: &str,
        ctx: ControlContext,
    ) -> KernelResult<ExtensionConfigTestResult> {
        let ext_id = parse_extension_id(id).map_err(|err| map_server_error("config.test", err))?;
        let (test_action, config_revision, state, connected) = {
            let gw = self.gateway.upgrade();
            let map = self
                .handles
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = map
                .get(&ext_id)
                .ok_or_else(|| KernelError::NotFound(format!("extension '{ext_id}' not found")))?;
            let snap = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let summary = snap.to_summary(gw.as_deref());
            let state = match summary.management {
                proto::ExtensionManagement::Supervised { state, .. } => state,
                proto::ExtensionManagement::External { .. } => ExtensionRuntimeState::Running,
            };
            let resolved_action = snap
                .installed
                .manifest
                .config
                .resolve_test_action(&ext_id)
                .map_err(KernelError::InvalidArgument)?;
            (
                resolved_action,
                snap.config_revision,
                state,
                summary.connected,
            )
        };
        let Some(action_op) = test_action else {
            return Err(KernelError::InvalidArgument(format!(
                "extension '{ext_id}' does not declare config.test_action"
            )));
        };
        if !connected {
            return Err(KernelError::InvalidArgument(format!(
                "extension '{ext_id}' is not connected (state: {})",
                state.as_str()
            )));
        }
        let Some((namespace, action)) = action_op.split_once('.') else {
            return Err(KernelError::InvalidArgument(format!(
                "invalid config.test_action '{action_op}'"
            )));
        };
        let Some(gw) = self.gateway.upgrade() else {
            return Err(KernelError::InvalidArgument("gateway shut down".to_owned()));
        };

        let started = Instant::now();
        let res = gw
            .invoke_control_service(
                namespace,
                action,
                json!({ "config_revision": config_revision }),
                ctx,
            )
            .await;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match res {
            Ok(details) => {
                let message = details
                    .get("message")
                    .and_then(Value::as_str)
                    .map_or_else(|| "configuration probe succeeded".to_owned(), str::to_owned);
                let ok = details.get("ok").and_then(Value::as_bool).unwrap_or(true);
                Ok(ExtensionConfigTestResult {
                    ok,
                    latency_ms,
                    message,
                    details: Some(details),
                })
            }
            Err(KernelError::Cancelled) => Err(KernelError::Cancelled),
            Err(err) => Ok(ExtensionConfigTestResult {
                ok: false,
                latency_ms,
                message: err.to_string(),
                details: None,
            }),
        }
    }

    fn build_dependency_graph(&self) -> ExtensionDependencyGraph {
        build_dependency_graph_from(&self.handles, self.gateway.upgrade().as_deref())
    }

    fn compute_boot_missing_deps_for_item(&self, item: &InstalledExtension) -> Vec<ContractId> {
        if item.manifest.contracts.requires.is_empty() {
            return Vec::new();
        }
        let mut graph = self.build_dependency_graph();
        graph.upsert(ExtensionDependencyNode {
            id: item.id.clone(),
            package: Some(item.manifest.extension.package.clone()),
            enabled: item.state.enabled,
            running: false,
            provides: item.manifest.contracts.provides.clone(),
            requires: item.manifest.contracts.requires.clone(),
            optional: item.manifest.contracts.optional.clone(),
        });
        graph.unsatisfied_requires(&item.id, true)
    }

    fn ensure_dependency_watcher_started(&self) {
        let already_running = self
            .dep_watcher
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if already_running {
            return;
        }
        let rx = self
            .gateway
            .upgrade()
            .map(|gw| gw.subscribe_extension_sessions());
        self.start_dependency_watcher_with(rx);
    }

    fn start_dependency_watcher_with(&self, session_rx: Option<watch::Receiver<u64>>) {
        let Some(mut rx) = session_rx else {
            return;
        };
        let handles = Arc::clone(&self.handles);
        let gateway = Weak::clone(&self.gateway);
        let signals = Arc::clone(&self.signals);
        let task = tokio::spawn(async move {
            // Immediate pass catches providers that already connected before the loop began.
            reconcile_waiting_dependencies_from(&handles, gateway.upgrade().as_deref(), &signals)
                .await;
            while rx.changed().await.is_ok() {
                let Some(gw) = gateway.upgrade() else {
                    break;
                };
                reconcile_waiting_dependencies_from(&handles, Some(gw.as_ref()), &signals).await;
            }
        });
        let prev = self
            .dep_watcher
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(task);
        if let Some(old) = prev {
            old.abort();
        }
    }

    async fn sync_lockfile_locked(&self) {
        let lockfile = self.build_lockfile();
        let disk = self.disk.clone();
        match tokio::task::spawn_blocking(move || disk.write_lockfile(&lockfile)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                warn!(error = %err, "failed to write extensions.lock");
            }
            Err(err) => {
                warn!(error = %err, "extensions.lock write task panicked");
            }
        }
    }

    fn config_schema_for(&self, id: &ExtensionId) -> Result<ExtensionConfigSchema> {
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let handle = map
            .get(id)
            .ok_or_else(|| ServerError::InvalidArgument(format!("extension '{id}' not found")))?;
        let schema = handle
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .installed
            .manifest
            .config
            .clone();
        Ok(schema)
    }

    fn resolve_suggestion_sources(
        &self,
        schema: &ExtensionConfigSchema,
    ) -> BTreeMap<ConfigSuggestionSource, Vec<String>> {
        let mut out = BTreeMap::new();
        for field in &schema.fields {
            let Some(source) = field.suggestion_source else {
                continue;
            };
            if out.contains_key(&source) {
                continue;
            }
            let values = match source {
                ConfigSuggestionSource::OracleModels => self
                    .gateway
                    .upgrade()
                    .map_or_else(Vec::new, |gw| gw.list_model_ids()),
                ConfigSuggestionSource::Extensions => self
                    .handles
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .map(ToString::to_string)
                    .collect(),
            };
            out.insert(source, values);
        }
        out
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

fn emit_extensions_changed_via(signals: &RwLock<Weak<SignalBus>>) {
    let bus = signals
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade();
    if let Some(bus) = bus {
        bus.publish_fact_with(|| Signal::RuntimeChanged {
            kind: RuntimeChangeKind::Extensions,
        });
    }
}

fn build_dependency_graph_from(
    handles: &RwLock<BTreeMap<ExtensionId, ExtensionHandle>>,
    gateway: Option<&Gateway>,
) -> ExtensionDependencyGraph {
    let mut nodes: BTreeMap<ExtensionId, ExtensionDependencyNode> = BTreeMap::new();
    {
        let map = handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, handle) in map.iter() {
            let snap = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let has_upcalls = !snap.installed.manifest.permissions.upcalls.is_empty();
            let connected = gateway
                .and_then(|gw| gw.extension_session_epoch(&id.source_id()))
                .is_some();
            let running = if has_upcalls {
                connected
            } else {
                snap.installed.state.enabled
                    && snap.config_ready
                    && snap.deps_ready
                    && matches!(
                        snap.state,
                        ExtensionRuntimeState::Starting | ExtensionRuntimeState::Running
                    )
            };
            nodes.insert(
                id.clone(),
                ExtensionDependencyNode {
                    id: id.clone(),
                    package: Some(snap.installed.manifest.extension.package.clone()),
                    enabled: snap.installed.state.enabled,
                    running,
                    provides: snap.installed.manifest.contracts.provides.clone(),
                    requires: snap.installed.manifest.contracts.requires.clone(),
                    optional: snap.installed.manifest.contracts.optional.clone(),
                },
            );
        }
    }

    if let Some(gw) = gateway {
        for (peer_id, running, advertised) in gw.extension_peer_contracts() {
            if let Some(node) = nodes.get_mut(&peer_id) {
                if running {
                    node.running = true;
                }
                for contract in advertised {
                    node.provides.insert(contract);
                }
            } else {
                nodes.insert(
                    peer_id.clone(),
                    ExtensionDependencyNode {
                        id: peer_id,
                        package: None,
                        enabled: true,
                        running,
                        provides: advertised.into_iter().collect(),
                        requires: BTreeSet::new(),
                        optional: BTreeSet::new(),
                    },
                );
            }
        }
    }

    ExtensionDependencyGraph::build(nodes.into_values())
}

fn order_installed_topologically(
    installed: Vec<InstalledExtension>,
    gateway: Option<&Gateway>,
) -> Vec<InstalledExtension> {
    let mut by_id: BTreeMap<ExtensionId, InstalledExtension> = installed
        .into_iter()
        .map(|item| (item.id.clone(), item))
        .collect();
    let mut nodes: Vec<ExtensionDependencyNode> = by_id
        .values()
        .map(|item| ExtensionDependencyNode {
            id: item.id.clone(),
            package: Some(item.manifest.extension.package.clone()),
            enabled: item.state.enabled,
            running: false,
            provides: item.manifest.contracts.provides.clone(),
            requires: item.manifest.contracts.requires.clone(),
            optional: item.manifest.contracts.optional.clone(),
        })
        .collect();
    if let Some(gw) = gateway {
        for (peer_id, running, advertised) in gw.extension_peer_contracts() {
            if !by_id.contains_key(&peer_id) {
                nodes.push(ExtensionDependencyNode {
                    id: peer_id,
                    package: None,
                    enabled: true,
                    running,
                    provides: advertised.into_iter().collect(),
                    requires: BTreeSet::new(),
                    optional: BTreeSet::new(),
                });
            }
        }
    }

    let graph = ExtensionDependencyGraph::build(nodes);
    let mut ordered = Vec::with_capacity(by_id.len());
    match graph.topological_order() {
        Ok(topo) => {
            for id in topo {
                if let Some(item) = by_id.remove(&id) {
                    ordered.push(item);
                }
            }
        }
        Err(cycle) => {
            warn!(
                cycle = %format_cycle(&cycle),
                "detected extension dependency cycle on disk during recovery; falling back to sorted boot order"
            );
        }
    }
    ordered.extend(by_id.into_values());
    ordered
}

async fn reconcile_waiting_dependencies_from(
    handles: &RwLock<BTreeMap<ExtensionId, ExtensionHandle>>,
    gateway: Option<&Gateway>,
    signals: &RwLock<Weak<SignalBus>>,
) {
    let graph = build_dependency_graph_from(handles, gateway);
    let candidates: Vec<(
        ExtensionId,
        mpsc::UnboundedSender<SupervisorCommand>,
        Vec<ContractId>,
    )> = {
        let map = handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.iter()
            .filter_map(|(id, handle)| {
                let snap = handle
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !snap.installed.state.enabled || !snap.config_ready {
                    return None;
                }
                if snap.installed.manifest.contracts.requires.is_empty() {
                    return None;
                }
                let next_missing = graph.unsatisfied_requires(id, true);
                let waiting_now = snap.state == ExtensionRuntimeState::NeedsDependencies;
                if waiting_now && next_missing != snap.missing_dependencies {
                    Some((id.clone(), handle.cmd_tx.clone(), next_missing))
                } else {
                    None
                }
            })
            .collect()
    };

    let mut woke_any = false;
    for (id, tx, missing) in candidates {
        let became_ready = missing.is_empty();
        if send_supervisor_command(&id, &tx, |ack| SupervisorCommand::DepsReconciled {
            missing_dependencies: missing,
            ack,
        })
        .await
        .is_ok()
            && became_ready
        {
            woke_any = true;
            info!(
                extension_id = %id,
                "dependencies satisfied; waking extension from NeedsDependencies"
            );
        }
    }
    if woke_any {
        emit_extensions_changed_via(signals);
    }
}

fn format_broken_dependents(broken: &[(ExtensionId, Vec<ContractId>)]) -> String {
    broken
        .iter()
        .map(|(dep, contracts)| {
            let list = contracts
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!("{dep} requires [{list}]")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn format_cycle(cycle: &[ExtensionId]) -> String {
    cycle
        .iter()
        .map(ExtensionId::as_str)
        .collect::<Vec<_>>()
        .join(" -> ")
}

fn format_recommended_provider_hints(
    missing: &[ContractId],
    recommended: &BTreeMap<ContractId, proto::PackageId>,
) -> String {
    let hints: Vec<String> = missing
        .iter()
        .filter_map(|c| recommended.get(c).map(|pkg| format!("{c} -> {pkg}")))
        .collect();
    if hints.is_empty() {
        String::new()
    } else {
        format!("; recommended providers: {}", hints.join(", "))
    }
}

async fn wait_zero_upcall_stability(
    state_rx: &mut watch::Receiver<SupervisorStatus>,
    target_generation: u64,
) -> ReadinessOutcome {
    let start_deadline = tokio::time::Instant::now() + CONNECT_WAIT_TIMEOUT;
    loop {
        if state_rx.borrow().generation >= target_generation {
            break;
        }
        let sleep = tokio::time::sleep_until(start_deadline);
        tokio::select! {
            biased;
            res = state_rx.changed() => {
                if res.is_err() {
                    return ReadinessOutcome::Failed("extension supervisor exited".to_owned());
                }
            }
            () = sleep => return ReadinessOutcome::TimedOut,
        }
    }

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
            () = sleep => {
                return inspect_supervisor_failure(state_rx, target_generation)
                    .unwrap_or(ReadinessOutcome::Ready);
            }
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
        ExtensionRuntimeState::NeedsConfig
        | ExtensionRuntimeState::NeedsDependencies
        | ExtensionRuntimeState::Starting
        | ExtensionRuntimeState::Running
        | ExtensionRuntimeState::Stopped => None,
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

#[async_trait]
impl ExtensionSupervisor for ExtensionHost {
    fn list_supervised(&self) -> Vec<ExtensionSummary> {
        self.list_extensions()
    }

    fn get_supervised(&self, id: &ExtensionId) -> Option<ExtensionDetail> {
        let gw = self.gateway.upgrade();
        let map = self
            .handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(id).map(|handle| {
            handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .to_detail(gw.as_deref())
        })
    }

    fn is_supervised(&self, id: &ExtensionId) -> bool {
        self.handles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    async fn install(&self, req: ExtensionInstallRequest) -> KernelResult<ExtensionInstallResult> {
        Self::install(self, req)
            .await
            .map_err(|err| map_server_error("install", err))
    }

    async fn remove(&self, id: &ExtensionId, force: bool) -> KernelResult<ExtensionRemoveResult> {
        self.remove_extension(id.as_str(), force)
            .await
            .map_err(|err| map_server_error("remove", err))
    }

    async fn set_enabled(
        &self,
        id: &ExtensionId,
        enabled: bool,
        force: bool,
    ) -> KernelResult<ExtensionSummary> {
        let action = if enabled { "enable" } else { "disable" };
        Self::set_enabled(self, id.as_str(), enabled, force)
            .await
            .map_err(|err| map_server_error(action, err))
    }

    async fn reload(&self, id: &ExtensionId) -> KernelResult<ExtensionSummary> {
        self.reload_extension(id.as_str())
            .await
            .map_err(|err| map_server_error("reload", err))
    }

    async fn rollback(
        &self,
        id: &ExtensionId,
        force: bool,
    ) -> KernelResult<ExtensionRollbackResult> {
        self.rollback_extension(id.as_str(), force)
            .await
            .map_err(|err| map_server_error("rollback", err))
    }

    fn dependency_graph(&self) -> KernelResult<ExtensionDependencyGraphView> {
        Ok(self.dependency_graph_view())
    }

    fn lockfile(&self) -> KernelResult<ExtensionLockfile> {
        Ok(self.build_lockfile())
    }

    fn trust_list(&self) -> KernelResult<ExtensionTrustStore> {
        Ok(Self::trust_list(self))
    }

    async fn trust_add(&self, req: ExtensionTrustAddRequest) -> KernelResult<TrustedKeyRecord> {
        Self::trust_add(self, req)
            .await
            .map_err(|err| map_server_error("trust.add", err))
    }

    async fn trust_remove(&self, key_id: &str) -> KernelResult<bool> {
        Self::trust_remove(self, key_id)
            .await
            .map_err(|err| map_server_error("trust.remove", err))
    }

    async fn trust_record_watermark(&self, registry_url: &str, sequence: u64) -> KernelResult<u64> {
        Self::trust_record_watermark(self, registry_url, sequence)
            .await
            .map_err(|err| map_server_error("trust.watermark", err))
    }

    async fn config_get(&self, id: &ExtensionId) -> KernelResult<ExtensionConfigView> {
        self.get_extension_config(id.as_str())
            .await
            .map_err(|err| map_server_error("config.get", err))
    }

    async fn config_patch(
        &self,
        req: ExtensionConfigPatchRequest,
    ) -> KernelResult<ExtensionConfigPatchResult> {
        self.patch_extension_config(req)
            .await
            .map_err(|err| map_server_error("config.patch", err))
    }

    async fn config_self(&self, id: &ExtensionId) -> KernelResult<ExtensionConfigSnapshot> {
        self.self_extension_config(id)
            .await
            .map_err(|err| map_server_error("config.self", err))
    }

    async fn config_test(
        &self,
        id: &ExtensionId,
        ctx: ControlContext,
    ) -> KernelResult<ExtensionConfigTestResult> {
        self.test_extension_config(id.as_str(), ctx).await
    }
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

async fn shutdown_extension_handle(mut handle: ExtensionHandle) {
    let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
    if tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, &mut handle.task)
        .await
        .is_err()
    {
        handle.task.abort();
        let _ = handle.task.await;
    }
}
