// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-extension asynchronous OS process-group supervisor (`process-wrap`, `env_clear()`,
//! graceful `ExtensionServerFrame::Shutdown` + `SIGTERM` drain strictly BEFORE revoking the
//! ephemeral 256-bit in-memory least-privilege token, bounded non-UTF-8-safe pipe draining,
//! event-driven `watch` status notifications, and jittered crash backoff).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use host::extension::{
    OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR,
};
use host::process::{compute_jittered_backoff, spawn_bounded_pipe_drain};
use kernel::gateway::{Gateway, TokenPolicy};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use proto::{
    ConfigApplyAction, ConfigReloadMode, ContractId, ExtensionDetail, ExtensionManagement,
    ExtensionManifest, ExtensionPermissions, ExtensionRuntimeState, ExtensionSummary,
};
use rand::RngExt as _;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};
use zeroize::{Zeroize as _, Zeroizing};

use crate::env::ExtensionHostEnv;
use crate::extensions::config_store::ConfigReadiness;
use crate::extensions::registry::InstalledExtension;

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const HEALTHY_UPTIME_RESET: Duration = Duration::from_secs(30);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(200);
const MAX_STDERR_LINES: usize = 256;
const MAX_STDERR_LINE_BYTES: usize = 512;

/// Event-driven lifecycle status published over `watch` on every spawn or state transition.
#[derive(Debug, Clone)]
pub(crate) struct SupervisorStatus {
    pub(crate) state: ExtensionRuntimeState,
    pub(crate) generation: u64,
    pub(crate) last_error: Option<String>,
}

/// Live point-in-time operational snapshot updated by the supervisor and read lock-free by RPCs.
pub(crate) struct ExtensionSnapshot {
    pub(crate) installed: InstalledExtension,
    pub(crate) state: ExtensionRuntimeState,
    pub(crate) pid: Option<u32>,
    pub(crate) restarts: u64,
    pub(crate) last_error: Option<String>,
    pub(crate) config_ready: bool,
    pub(crate) config_revision: u64,
    pub(crate) missing_config: Vec<String>,
    pub(crate) deps_ready: bool,
    pub(crate) missing_dependencies: Vec<ContractId>,
    pub(crate) stderr_tail: Arc<StdMutex<VecDeque<String>>>,
}

impl ExtensionSnapshot {
    fn new(
        installed: InstalledExtension,
        readiness: &ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
    ) -> Self {
        let deps_ready = missing_dependencies.is_empty();
        let state = initial_state_for(installed.state.enabled, readiness.ready, deps_ready);
        Self {
            installed,
            state,
            pid: None,
            restarts: 0,
            last_error: None,
            config_ready: readiness.ready,
            config_revision: readiness.revision,
            missing_config: readiness.missing_required.clone(),
            deps_ready,
            missing_dependencies,
            stderr_tail: Arc::new(StdMutex::new(VecDeque::with_capacity(MAX_STDERR_LINES))),
        }
    }

    pub(crate) fn to_summary(&self, gateway: Option<&Gateway>) -> ExtensionSummary {
        let source_id = self.installed.id.source_id();
        let epoch = gateway.and_then(|gw| gw.extension_session_epoch(&source_id));
        let connected = epoch.is_some();
        let effective_state = if connected && self.state == ExtensionRuntimeState::Starting {
            ExtensionRuntimeState::Running
        } else {
            self.state
        };
        let permissions = self
            .installed
            .manifest
            .bind_permissions(&self.installed.id)
            .unwrap_or_else(|_| ExtensionPermissions::minimal(self.installed.id.clone()));
        ExtensionSummary {
            id: self.installed.id.clone(),
            package: Some(self.installed.manifest.extension.package.clone()),
            name: self.installed.manifest.extension.name.clone(),
            description: proto::normalize_extension_metadata_field(
                "description",
                self.installed.manifest.extension.description.as_deref(),
                proto::MAX_EXTENSION_DESCRIPTION_BYTES,
            )
            .ok()
            .flatten(),
            version: Some(self.installed.manifest.extension.version.clone()),
            platform: None,
            api_level: Some(self.installed.manifest.extension.api_level),
            connected,
            epoch,
            last_seen_at: None,
            control_namespaces: Vec::new(),
            interfaces: Vec::new(),
            signal_contracts: Vec::new(),
            provides: self
                .installed
                .manifest
                .contracts
                .provides
                .iter()
                .cloned()
                .collect(),
            requires: self
                .installed
                .manifest
                .contracts
                .requires
                .iter()
                .cloned()
                .collect(),
            permissions,
            management: ExtensionManagement::Supervised {
                enabled: self.installed.state.enabled,
                state: effective_state,
                pid: self.pid,
                restarts: self.restarts,
                config_revision: self.config_revision,
                missing_config: self.missing_config.clone(),
                missing_dependencies: self.missing_dependencies.clone(),
                rollback_available: self.installed.rollback_available,
                last_error: self.last_error.clone(),
            },
        }
    }

    pub(crate) fn to_detail(&self, gateway: Option<&Gateway>) -> ExtensionDetail {
        let stderr_tail = self.stderr_tail_snapshot();
        ExtensionDetail {
            summary: self.to_summary(gateway),
            manifest: Some(self.installed.manifest.clone()),
            installed_at_ms: Some(self.installed.state.installed_at_ms),
            stderr_tail,
        }
    }

    pub(crate) fn stderr_tail_snapshot(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .map_or_else(|_| Vec::new(), |ring| ring.iter().cloned().collect())
    }
}

/// Reconciliation outcome reported back by [`SupervisorCommand::ConfigReconciled`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConfigReconcileResult {
    pub(crate) generation: u64,
    pub(crate) applied: ConfigApplyAction,
}

pub(crate) enum SupervisorCommand {
    SetEnabled {
        enabled: bool,
        readiness: ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
        ack: oneshot::Sender<u64>,
    },
    /// Gracefully stops the active process and pauses restarts so `bundle/` can be swapped safely.
    Suspend {
        ack: oneshot::Sender<()>,
    },
    Reload {
        installed: Box<InstalledExtension>,
        readiness: ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
        ack: oneshot::Sender<u64>,
    },
    ConfigReconciled {
        readiness: ConfigReadiness,
        reload: ConfigReloadMode,
        ack: oneshot::Sender<ConfigReconcileResult>,
    },
    /// Reconciles boot-time `[contracts].requires` readiness; wakes extensions waiting in
    /// `NeedsDependencies` once providers are `Running`, without killing already-running processes.
    DepsReconciled {
        missing_dependencies: Vec<ContractId>,
        ack: oneshot::Sender<u64>,
    },
    /// Marks `rollback_available` in the live snapshot after `.last-good/` promotion.
    SetRollbackAvailable {
        available: bool,
    },
    Shutdown,
}

pub(crate) struct ExtensionHandle {
    pub(crate) snapshot: Arc<RwLock<ExtensionSnapshot>>,
    pub(crate) state_rx: watch::Receiver<SupervisorStatus>,
    pub(crate) cmd_tx: mpsc::UnboundedSender<SupervisorCommand>,
    pub(crate) task: JoinHandle<()>,
}

#[derive(Clone)]
pub(crate) struct SupervisorDeps {
    pub(crate) gateway: Weak<Gateway>,
    pub(crate) loopback_endpoint: String,
    pub(crate) workspace_dir: PathBuf,
    pub(crate) env: Arc<ExtensionHostEnv>,
}

pub(crate) fn spawn_extension_supervisor(
    installed: InstalledExtension,
    readiness: &ConfigReadiness,
    missing_dependencies: Vec<ContractId>,
    deps: SupervisorDeps,
) -> ExtensionHandle {
    let deps_ready = missing_dependencies.is_empty();
    let initial_state = initial_state_for(installed.state.enabled, readiness.ready, deps_ready);
    let snapshot = Arc::new(RwLock::new(ExtensionSnapshot::new(
        installed.clone(),
        readiness,
        missing_dependencies,
    )));
    let (state_tx, state_rx) = watch::channel(SupervisorStatus {
        state: initial_state,
        generation: 0,
        last_error: None,
    });
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let actor = ExtensionActor {
        installed,
        config_ready: readiness.ready,
        deps_ready,
        deps,
        snapshot: Arc::clone(&snapshot),
        state_tx,
        active: None,
        generation: 0,
        consecutive_failures: 0,
    };
    let task = tokio::spawn(actor.run(cmd_rx));
    ExtensionHandle {
        snapshot,
        state_rx,
        cmd_tx,
        task,
    }
}

const fn initial_state_for(
    enabled: bool,
    config_ready: bool,
    deps_ready: bool,
) -> ExtensionRuntimeState {
    if !enabled {
        ExtensionRuntimeState::Disabled
    } else if !config_ready {
        ExtensionRuntimeState::NeedsConfig
    } else if !deps_ready {
        ExtensionRuntimeState::NeedsDependencies
    } else {
        ExtensionRuntimeState::Starting
    }
}

struct ActiveProcess {
    child: Box<dyn ChildWrapper>,
    gateway: Weak<Gateway>,
    token: Zeroizing<String>,
    started_at: Instant,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl ActiveProcess {
    fn revoke_token(&mut self) {
        revoke_ephemeral_token(&self.gateway, &mut self.token);
    }

    async fn drain_pipes(&mut self) {
        let drain_one = |task: Option<JoinHandle<()>>| async move {
            if let Some(mut handle) = task
                && tokio::time::timeout(PIPE_DRAIN_GRACE, &mut handle)
                    .await
                    .is_err()
            {
                handle.abort();
            }
        };
        tokio::join!(
            drain_one(self.stdout_task.take()),
            drain_one(self.stderr_task.take()),
        );
    }
}

impl Drop for ActiveProcess {
    fn drop(&mut self) {
        // Safeguard: if the supervisor task is aborted abruptly (`abort_all`), guarantee the
        // ephemeral memory token is revoked and zeroized even when `stop_active_process` was bypassed.
        self.revoke_token();
        for task in [self.stdout_task.take(), self.stderr_task.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
    }
}

struct SpawnedChild {
    child: Box<dyn ChildWrapper>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

struct ExtensionActor {
    installed: InstalledExtension,
    config_ready: bool,
    deps_ready: bool,
    deps: SupervisorDeps,
    snapshot: Arc<RwLock<ExtensionSnapshot>>,
    state_tx: watch::Sender<SupervisorStatus>,
    active: Option<ActiveProcess>,
    generation: u64,
    consecutive_failures: u32,
}

impl ExtensionActor {
    async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<SupervisorCommand>) {
        let mut retry_at: Option<Instant> = None;

        if !self.installed.state.enabled {
            self.set_state(ExtensionRuntimeState::Disabled, None, None);
        } else if !self.config_ready {
            self.set_state(ExtensionRuntimeState::NeedsConfig, None, None);
        } else if !self.deps_ready {
            self.set_state(ExtensionRuntimeState::NeedsDependencies, None, None);
        } else {
            retry_at = self.try_spawn();
        }

        loop {
            let timer = async move {
                match retry_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(timer);

            let has_active = self.active.is_some();
            tokio::select! {
                biased;

                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    if self.handle_command(cmd, &mut retry_at).await {
                        break;
                    }
                }

                exit_res = async {
                    match self.active.as_mut() {
                        Some(proc) => wait_child_exit(proc.child.as_mut()).await,
                        None => std::future::pending().await,
                    }
                }, if has_active => {
                    retry_at = self.handle_process_exit(exit_res).await;
                }

                () = &mut timer, if retry_at.is_some() => {
                    retry_at = None;
                    if self.installed.state.enabled
                        && self.config_ready
                        && self.deps_ready
                        && self.active.is_none()
                    {
                        retry_at = self.try_spawn();
                    }
                }
            }
        }

        self.stop_active_process().await;
    }

    async fn handle_command(
        &mut self,
        cmd: SupervisorCommand,
        retry_at: &mut Option<Instant>,
    ) -> bool {
        match cmd {
            SupervisorCommand::SetEnabled {
                enabled,
                readiness,
                missing_dependencies,
                ack,
            } => {
                self.handle_set_enabled(enabled, &readiness, missing_dependencies, retry_at)
                    .await;
                let _ = ack.send(self.generation);
                false
            }
            SupervisorCommand::Suspend { ack } => {
                *retry_at = None;
                self.stop_active_process().await;
                self.set_state(ExtensionRuntimeState::Stopped, None, None);
                let _ = ack.send(());
                false
            }
            SupervisorCommand::Reload {
                installed,
                readiness,
                missing_dependencies,
                ack,
            } => {
                self.handle_reload(*installed, &readiness, missing_dependencies, retry_at)
                    .await;
                let _ = ack.send(self.generation);
                false
            }
            SupervisorCommand::ConfigReconciled {
                readiness,
                reload,
                ack,
            } => {
                let result = self.reconcile_config(readiness, reload, retry_at).await;
                let _ = ack.send(result);
                false
            }
            SupervisorCommand::DepsReconciled {
                missing_dependencies,
                ack,
            } => {
                self.handle_deps_reconciled(missing_dependencies, retry_at);
                let _ = ack.send(self.generation);
                false
            }
            SupervisorCommand::SetRollbackAvailable { available } => {
                self.installed.rollback_available = available;
                let mut snap = self
                    .snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                snap.installed.rollback_available = available;
                false
            }
            SupervisorCommand::Shutdown => {
                self.stop_active_process().await;
                self.set_state(ExtensionRuntimeState::Stopped, None, None);
                true
            }
        }
    }

    async fn handle_set_enabled(
        &mut self,
        enabled: bool,
        readiness: &ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
        retry_at: &mut Option<Instant>,
    ) {
        self.installed.state.enabled = enabled;
        self.apply_readiness(readiness);
        self.apply_deps_readiness(missing_dependencies);
        self.consecutive_failures = 0;
        *retry_at = None;
        {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.installed.state.enabled = enabled;
        }
        if !enabled {
            self.stop_active_process().await;
            self.set_state(ExtensionRuntimeState::Disabled, None, None);
        } else if !self.config_ready {
            self.stop_active_process().await;
            self.set_state(ExtensionRuntimeState::NeedsConfig, None, None);
        } else if !self.deps_ready {
            self.stop_active_process().await;
            self.set_state(ExtensionRuntimeState::NeedsDependencies, None, None);
        } else if self.active.is_none() {
            *retry_at = self.try_spawn();
        }
    }

    async fn handle_reload(
        &mut self,
        installed: InstalledExtension,
        readiness: &ConfigReadiness,
        missing_dependencies: Vec<ContractId>,
        retry_at: &mut Option<Instant>,
    ) {
        self.stop_active_process().await;
        self.installed = installed;
        self.apply_readiness(readiness);
        self.apply_deps_readiness(missing_dependencies);
        self.consecutive_failures = 0;
        *retry_at = None;
        {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.installed = self.installed.clone();
            if let Ok(mut ring) = snap.stderr_tail.lock() {
                ring.clear();
            }
        }
        if !self.installed.state.enabled {
            self.set_state(ExtensionRuntimeState::Disabled, None, None);
        } else if !self.config_ready {
            self.set_state(ExtensionRuntimeState::NeedsConfig, None, None);
        } else if !self.deps_ready {
            self.set_state(ExtensionRuntimeState::NeedsDependencies, None, None);
        } else {
            *retry_at = self.try_spawn();
        }
    }

    fn handle_deps_reconciled(
        &mut self,
        missing_dependencies: Vec<ContractId>,
        retry_at: &mut Option<Instant>,
    ) {
        self.apply_deps_readiness(missing_dependencies);
        // Runtime fault isolation (ADR 0028): never kill an already-running process when
        // a provider restarts; only transition waiting `NeedsDependencies` -> `Starting`.
        if self.installed.state.enabled && self.config_ready && self.active.is_none() {
            if self.deps_ready {
                let cur_state = self
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .state;
                if cur_state == ExtensionRuntimeState::NeedsDependencies {
                    *retry_at = None;
                    self.consecutive_failures = 0;
                    *retry_at = self.try_spawn();
                }
            } else {
                self.set_state(ExtensionRuntimeState::NeedsDependencies, None, None);
            }
        }
    }

    async fn reconcile_config(
        &mut self,
        readiness: ConfigReadiness,
        reload: ConfigReloadMode,
        retry_at: &mut Option<Instant>,
    ) -> ConfigReconcileResult {
        let prev_state = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state;
        let revision = readiness.revision;
        self.apply_readiness(&readiness);

        if !self.installed.state.enabled {
            return ConfigReconcileResult {
                generation: self.generation,
                applied: ConfigApplyAction::SavedInactive,
            };
        }
        if !self.config_ready {
            let was_running_or_retrying = self.active.is_some()
                || retry_at.is_some()
                || matches!(
                    prev_state,
                    ExtensionRuntimeState::Starting
                        | ExtensionRuntimeState::Running
                        | ExtensionRuntimeState::Degraded
                );
            *retry_at = None;
            self.consecutive_failures = 0;
            self.stop_active_process().await;
            self.set_state(ExtensionRuntimeState::NeedsConfig, None, None);
            return ConfigReconcileResult {
                generation: self.generation,
                applied: if was_running_or_retrying {
                    ConfigApplyAction::StoppedForConfig
                } else {
                    ConfigApplyAction::SavedInactive
                },
            };
        }

        if self.active.is_some() {
            match reload {
                ConfigReloadMode::Hot => {
                    let notified = self.deps.gateway.upgrade().is_some_and(|gw| {
                        gw.notify_extension_config_changed(&self.installed.id.source_id(), revision)
                    });
                    if notified {
                        ConfigReconcileResult {
                            generation: self.generation,
                            applied: ConfigApplyAction::HotNotified,
                        }
                    } else {
                        *retry_at = None;
                        self.consecutive_failures = 0;
                        self.stop_active_process().await;
                        *retry_at = self.try_spawn();
                        ConfigReconcileResult {
                            generation: self.generation,
                            applied: ConfigApplyAction::Restarted,
                        }
                    }
                }
                ConfigReloadMode::Restart => {
                    *retry_at = None;
                    self.consecutive_failures = 0;
                    self.stop_active_process().await;
                    *retry_at = self.try_spawn();
                    ConfigReconcileResult {
                        generation: self.generation,
                        applied: ConfigApplyAction::Restarted,
                    }
                }
            }
        } else if !self.deps_ready {
            self.set_state(ExtensionRuntimeState::NeedsDependencies, None, None);
            ConfigReconcileResult {
                generation: self.generation,
                applied: ConfigApplyAction::SavedInactive,
            }
        } else {
            let was_degraded = prev_state == ExtensionRuntimeState::Degraded;
            *retry_at = None;
            self.consecutive_failures = 0;
            *retry_at = self.try_spawn();
            ConfigReconcileResult {
                generation: self.generation,
                applied: if was_degraded {
                    ConfigApplyAction::Restarted
                } else {
                    ConfigApplyAction::Started
                },
            }
        }
    }

    fn apply_readiness(&mut self, readiness: &ConfigReadiness) {
        self.config_ready = readiness.ready;
        let mut snap = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snap.config_ready = readiness.ready;
        snap.config_revision = readiness.revision;
        snap.missing_config.clone_from(&readiness.missing_required);
    }

    fn apply_deps_readiness(&mut self, missing_dependencies: Vec<ContractId>) {
        self.deps_ready = missing_dependencies.is_empty();
        let mut snap = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snap.deps_ready = self.deps_ready;
        snap.missing_dependencies = missing_dependencies;
    }

    fn try_spawn(&mut self) -> Option<Instant> {
        self.generation = self.generation.saturating_add(1);
        let Some(gateway) = self.deps.gateway.upgrade() else {
            self.set_state(ExtensionRuntimeState::Stopped, None, None);
            return None;
        };
        let source_id = self.installed.id.source_id();
        let mut raw_token = mint_ephemeral_extension_token();
        let perms = match self.installed.manifest.bind_permissions(&self.installed.id) {
            Ok(p) => p,
            Err(err) => {
                raw_token.zeroize();
                return self
                    .record_failure(&format!("failed to bind extension permissions: {err}"));
            }
        };
        let policy = TokenPolicy::extension(perms);
        if let Err(err) = gateway.set_memory_token(raw_token.as_str(), policy) {
            raw_token.zeroize();
            let reason = format!("failed to mint ephemeral extension token: {err}");
            return self.record_failure(&reason);
        }

        match self.spawn_child_process(raw_token.as_str(), source_id.as_str()) {
            Ok(spawned) => {
                let pid = spawned.child.id();
                let preserved_error = (self.consecutive_failures > 0)
                    .then(|| {
                        self.snapshot
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .last_error
                            .clone()
                    })
                    .flatten();
                self.set_state(ExtensionRuntimeState::Starting, pid, preserved_error);
                info!(
                    extension_id = %self.installed.id,
                    pid = ?pid,
                    generation = self.generation,
                    "spawned supervised extension process"
                );
                self.active = Some(ActiveProcess {
                    child: spawned.child,
                    gateway: Weak::clone(&self.deps.gateway),
                    token: raw_token,
                    started_at: Instant::now(),
                    stdout_task: spawned.stdout_task,
                    stderr_task: spawned.stderr_task,
                });
                None
            }
            Err(reason) => {
                revoke_ephemeral_token(&self.deps.gateway, &mut raw_token);
                self.record_failure(&reason)
            }
        }
    }

    fn spawn_child_process(
        &self,
        raw_token: &str,
        source_id_str: &str,
    ) -> std::result::Result<SpawnedChild, String> {
        let manifest: &ExtensionManifest = &self.installed.manifest;
        let (cmd_path, launch_args) = self.installed.resolve_launch()?;

        let mut cmd = Command::new(&cmd_path);
        cmd.args(&launch_args)
            .current_dir(&self.installed.bundle_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();

        let env_map = self.deps.env.env_for_extension(&manifest.runtime.pass_env);
        cmd.envs(env_map);
        cmd.env(OMACHINE_EXT_ENDPOINT, &self.deps.loopback_endpoint);
        cmd.env(OMACHINE_EXT_TOKEN, raw_token);
        cmd.env(OMACHINE_EXT_ID, self.installed.id.as_str());
        cmd.env(OMACHINE_EXT_SOURCE_ID, source_id_str);
        cmd.env(OMACHINE_EXT_DATA_DIR, &self.installed.data_dir);
        cmd.env(OMACHINE_EXT_WORKSPACE_DIR, &self.deps.workspace_dir);

        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(process_wrap::tokio::JobObject);
        wrapped.wrap(KillOnDrop);

        let mut child = wrapped
            .spawn()
            .map_err(|err| format!("failed to spawn '{}': {err}", cmd_path.display()))?;

        let stderr_ring = Arc::clone(
            &self
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stderr_tail,
        );
        let label = self.installed.id.to_string();
        let stdout_task = child.stdout().take().map(|stdout| {
            spawn_bounded_pipe_drain(label.clone(), "stdout", stdout, None, MAX_STDERR_LINE_BYTES)
        });
        let stderr_task = child.stderr().take().map(|stderr| {
            spawn_bounded_pipe_drain(
                label,
                "stderr",
                stderr,
                Some((stderr_ring, MAX_STDERR_LINES)),
                MAX_STDERR_LINE_BYTES,
            )
        });
        Ok(SpawnedChild {
            child,
            stdout_task,
            stderr_task,
        })
    }

    async fn handle_process_exit(
        &mut self,
        exit_res: std::io::Result<std::process::ExitStatus>,
    ) -> Option<Instant> {
        let mut proc = self.active.take()?;
        let ran_for = proc.started_at.elapsed();
        proc.revoke_token();
        proc.drain_pipes().await;
        if ran_for >= HEALTHY_UPTIME_RESET {
            self.consecutive_failures = 0;
        }
        let reason = match exit_res {
            Ok(status) => format!("extension process exited with status {status}"),
            Err(err) => format!("extension process wait error: {err}"),
        };
        if !self.installed.state.enabled {
            self.set_state(ExtensionRuntimeState::Disabled, None, None);
            return None;
        }
        if !self.config_ready {
            self.set_state(ExtensionRuntimeState::NeedsConfig, None, None);
            return None;
        }
        {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.restarts = snap.restarts.saturating_add(1);
        }
        self.record_failure(&reason)
    }

    fn record_failure(&mut self, reason: &str) -> Option<Instant> {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            warn!(
                extension_id = %self.installed.id,
                failures = self.consecutive_failures,
                error = %reason,
                "extension crash threshold tripped; marking failed until reload"
            );
            self.set_state(ExtensionRuntimeState::Failed, None, Some(reason.to_owned()));
            return None;
        }
        let delay =
            compute_jittered_backoff(self.consecutive_failures, BASE_BACKOFF_MS, MAX_BACKOFF_MS);
        warn!(
            extension_id = %self.installed.id,
            failures = self.consecutive_failures,
            retry_ms = delay.as_millis(),
            error = %reason,
            "extension degraded; scheduling restart backoff"
        );
        self.set_state(
            ExtensionRuntimeState::Degraded,
            None,
            Some(reason.to_owned()),
        );
        Some(Instant::now() + delay)
    }

    /// Gracefully stops the active process: signals `ExtensionServerFrame::Shutdown` + Unix
    /// `SIGTERM`, waits up to `GRACEFUL_STOP_TIMEOUT` so the extension can flush final Syscalls
    /// while its ephemeral token is still valid, escalates to hard kill on timeout, drains pipes,
    /// and **revokes + zeroizes the ephemeral token strictly after process exit**.
    async fn stop_active_process(&mut self) {
        let Some(mut proc) = self.active.take() else {
            return;
        };
        let source_id = self.installed.id.source_id();
        let ws_notified = self
            .deps
            .gateway
            .upgrade()
            .is_some_and(|gw| gw.notify_extension_shutdown(&source_id, "supervisor stopping"));

        #[cfg(unix)]
        {
            let _ = ws_notified;
            let _ = proc.child.signal(15); // SIGTERM entire process group
        }
        #[cfg(not(unix))]
        {
            if !ws_notified {
                let _ = proc.child.start_kill();
            }
        }

        if tokio::time::timeout(GRACEFUL_STOP_TIMEOUT, wait_child_exit(proc.child.as_mut()))
            .await
            .is_err()
        {
            let _ = Box::into_pin(proc.child.kill()).await;
            let _ = wait_child_exit(proc.child.as_mut()).await;
        }
        proc.drain_pipes().await;
        proc.revoke_token();
    }

    fn set_state(
        &self,
        state: ExtensionRuntimeState,
        pid: Option<u32>,
        last_error: Option<String>,
    ) {
        {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.state = state;
            snap.pid = pid;
            snap.last_error.clone_from(&last_error);
        }
        let _ = self.state_tx.send(SupervisorStatus {
            state,
            generation: self.generation,
            last_error,
        });
    }
}

/// Awaits child termination via event-driven OS wait (`SIGCHLD` / `WaitForSingleObject`),
/// backed by a lightweight `try_wait()` fallback so a missed `SIGCHLD` edge (e.g. when multiple
/// Tokio runtimes coexist in one process) can never strand a zombie or stall shutdown.
async fn wait_child_exit(
    child: &mut dyn ChildWrapper,
) -> std::io::Result<std::process::ExitStatus> {
    const REAP_FALLBACK_INTERVAL: Duration = Duration::from_millis(100);
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    loop {
        match tokio::time::timeout(REAP_FALLBACK_INTERVAL, child.wait()).await {
            Ok(res) => return res,
            Err(_) => {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
            }
        }
    }
}

fn revoke_ephemeral_token(gateway: &Weak<Gateway>, token: &mut Zeroizing<String>) {
    if !token.is_empty() {
        if let Some(gw) = gateway.upgrade() {
            let _ = gw.revoke_memory_token(token.as_str());
        }
        token.zeroize();
    }
}

fn mint_ephemeral_extension_token() -> Zeroizing<String> {
    let mut bytes = [0_u8; 32];
    rand::rng().fill(&mut bytes);
    let token = Zeroizing::new(format!("om_ext_{}", URL_SAFE_NO_PAD.encode(bytes)));
    bytes.zeroize();
    token
}
