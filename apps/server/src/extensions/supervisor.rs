// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-extension asynchronous OS process-group supervisor (`process-wrap`, `env_clear()`,
//! ephemeral 256-bit in-memory least-privilege token minted per run and revoked immediately on
//! exit, bounded 32-line `stderr` diagnostic ring, and jittered crash backoff).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use host::extension::{
    OMACHINE_EXT_DATA_DIR, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_ID, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_EXT_WORKSPACE_DIR,
};
use kernel::gateway::{Gateway, TokenPolicy};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use proto::{
    ExtensionDetail, ExtensionManifest, ExtensionRuntimeState, ExtensionSummary, SourceId,
};
use rand::RngExt as _;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{ChildStderr, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};
use zeroize::Zeroize as _;

use crate::env::ExtensionHostEnv;
use crate::extensions::registry::InstalledExtension;

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const HEALTHY_UPTIME_RESET: Duration = Duration::from_secs(30);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STDERR_LINES: usize = 32;
const MAX_STDERR_LINE_BYTES: usize = 256;

/// Live point-in-time operational snapshot updated by the supervisor and read lock-free by RPCs.
pub(crate) struct ExtensionSnapshot {
    pub(crate) installed: InstalledExtension,
    pub(crate) state: ExtensionRuntimeState,
    pub(crate) pid: Option<u32>,
    pub(crate) restarts: u64,
    pub(crate) last_error: Option<String>,
    pub(crate) stderr_tail: VecDeque<String>,
}

impl ExtensionSnapshot {
    fn new(installed: InstalledExtension) -> Self {
        let state = if installed.state.enabled {
            ExtensionRuntimeState::Starting
        } else {
            ExtensionRuntimeState::Disabled
        };
        Self {
            installed,
            state,
            pid: None,
            restarts: 0,
            last_error: None,
            stderr_tail: VecDeque::with_capacity(MAX_STDERR_LINES),
        }
    }

    pub(crate) fn to_summary(&self, gateway: Option<&Gateway>) -> ExtensionSummary {
        let source_id = SourceId::new(format!("ext:{}", self.installed.id)).ok();
        let epoch = source_id
            .as_ref()
            .and_then(|src| gateway.and_then(|gw| gw.extension_session_epoch(src)));
        let connected = epoch.is_some();
        let effective_state = if connected && self.state == ExtensionRuntimeState::Starting {
            ExtensionRuntimeState::Running
        } else {
            self.state
        };
        ExtensionSummary {
            id: self.installed.id.clone(),
            version: self.installed.manifest.extension.version.clone(),
            name: self.installed.manifest.extension.name.clone(),
            enabled: self.installed.state.enabled,
            state: effective_state,
            connected,
            pid: self.pid,
            epoch,
            restarts: self.restarts,
            permissions: self.installed.manifest.to_permissions(),
            last_error: self.last_error.clone(),
        }
    }

    pub(crate) fn to_detail(&self, gateway: Option<&Gateway>) -> ExtensionDetail {
        ExtensionDetail {
            summary: self.to_summary(gateway),
            manifest: self.installed.manifest.clone(),
            installed_at_ms: self.installed.state.installed_at_ms,
            stderr_tail: self.stderr_tail.iter().cloned().collect(),
        }
    }
}

pub(crate) enum SupervisorCommand {
    SetEnabled {
        enabled: bool,
        ack: oneshot::Sender<()>,
    },
    Reload {
        installed: Box<InstalledExtension>,
        ack: oneshot::Sender<()>,
    },
    Shutdown,
}

pub(crate) struct ExtensionHandle {
    pub(crate) snapshot: Arc<RwLock<ExtensionSnapshot>>,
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
    deps: SupervisorDeps,
) -> ExtensionHandle {
    let snapshot = Arc::new(RwLock::new(ExtensionSnapshot::new(installed.clone())));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let actor = ExtensionActor {
        installed,
        deps,
        snapshot: Arc::clone(&snapshot),
        active: None,
        consecutive_failures: 0,
    };
    let task = tokio::spawn(actor.run(cmd_rx));
    ExtensionHandle {
        snapshot,
        cmd_tx,
        task,
    }
}

struct ActiveProcess {
    child: Box<dyn ChildWrapper>,
    token: String,
    started_at: Instant,
    stderr_task: Option<JoinHandle<()>>,
}

type SpawnedChild = (Box<dyn ChildWrapper>, Option<JoinHandle<()>>);

struct ExtensionActor {
    installed: InstalledExtension,
    deps: SupervisorDeps,
    snapshot: Arc<RwLock<ExtensionSnapshot>>,
    active: Option<ActiveProcess>,
    consecutive_failures: u32,
}

impl ExtensionActor {
    async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<SupervisorCommand>) {
        let mut retry_at: Option<Instant> = None;

        if self.installed.state.enabled {
            retry_at = self.try_spawn();
        } else {
            self.set_state(ExtensionRuntimeState::Disabled, None, None);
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
                        Some(proc) => proc.child.wait().await,
                        None => std::future::pending().await,
                    }
                }, if has_active => {
                    retry_at = self.handle_process_exit(exit_res).await;
                }

                () = &mut timer, if retry_at.is_some() => {
                    retry_at = None;
                    if self.installed.state.enabled && self.active.is_none() {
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
            SupervisorCommand::SetEnabled { enabled, ack } => {
                self.installed.state.enabled = enabled;
                self.consecutive_failures = 0;
                *retry_at = None;
                {
                    let mut snap = self
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    snap.installed.state.enabled = enabled;
                }
                if enabled {
                    if self.active.is_none() {
                        *retry_at = self.try_spawn();
                    }
                } else {
                    self.stop_active_process().await;
                    self.set_state(ExtensionRuntimeState::Disabled, None, None);
                }
                let _ = ack.send(());
                false
            }
            SupervisorCommand::Reload { installed, ack } => {
                self.stop_active_process().await;
                self.installed = *installed;
                self.consecutive_failures = 0;
                *retry_at = None;
                {
                    let mut snap = self
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    snap.installed = self.installed.clone();
                    snap.stderr_tail.clear();
                }
                if self.installed.state.enabled {
                    *retry_at = self.try_spawn();
                } else {
                    self.set_state(ExtensionRuntimeState::Disabled, None, None);
                }
                let _ = ack.send(());
                false
            }
            SupervisorCommand::Shutdown => {
                self.stop_active_process().await;
                self.set_state(ExtensionRuntimeState::Stopped, None, None);
                true
            }
        }
    }

    fn try_spawn(&mut self) -> Option<Instant> {
        let Some(gateway) = self.deps.gateway.upgrade() else {
            self.set_state(ExtensionRuntimeState::Stopped, None, None);
            return None;
        };
        let source_id_str = format!("ext:{}", self.installed.id);
        let Ok(source_id) = SourceId::new(&source_id_str) else {
            self.set_state(
                ExtensionRuntimeState::Failed,
                None,
                Some(format!("invalid extension source_id '{source_id_str}'")),
            );
            return None;
        };

        let raw_token = mint_ephemeral_extension_token();
        let policy = TokenPolicy::extension(source_id, self.installed.manifest.to_permissions());
        if let Err(err) = gateway.set_memory_token(&raw_token, policy) {
            let reason = format!("failed to mint ephemeral extension token: {err}");
            return self.record_failure(&reason);
        }

        match self.spawn_child_process(&raw_token, &source_id_str) {
            Ok((child, stderr_task)) => {
                let pid = child.id();
                self.set_state(ExtensionRuntimeState::Starting, pid, None);
                info!(
                    extension_id = %self.installed.id,
                    pid = ?pid,
                    "spawned supervised extension process"
                );
                self.active = Some(ActiveProcess {
                    child,
                    token: raw_token,
                    started_at: Instant::now(),
                    stderr_task,
                });
                None
            }
            Err(reason) => {
                let _ = gateway.revoke_memory_token(&raw_token);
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
        let cmd_path = self.installed.command_path();

        let mut cmd = Command::new(&cmd_path);
        cmd.args(&manifest.runtime.args)
            .current_dir(&self.installed.bundle_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env_clear();

        let env_map = self.deps.env.env_for_extension(&manifest.runtime.pass_env);
        cmd.envs(env_map);
        cmd.env(OMACHINE_EXT_ENDPOINT, &self.deps.loopback_endpoint);
        cmd.env(OMACHINE_EXT_TOKEN, raw_token);
        cmd.env(OMACHINE_EXT_ID, &self.installed.id);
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
        let stderr_task = child.stderr().take().map(|stderr| {
            spawn_stderr_drain(
                self.installed.id.clone(),
                stderr,
                Arc::clone(&self.snapshot),
            )
        });
        Ok((child, stderr_task))
    }

    async fn handle_process_exit(
        &mut self,
        exit_res: std::io::Result<std::process::ExitStatus>,
    ) -> Option<Instant> {
        let mut proc = self.active.take()?;
        let ran_for = proc.started_at.elapsed();
        self.revoke_process_token(&mut proc.token);
        if let Some(task) = proc.stderr_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), task).await;
        }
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
        let delay = compute_jittered_backoff(self.consecutive_failures);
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

    async fn stop_active_process(&mut self) {
        let Some(mut proc) = self.active.take() else {
            return;
        };
        self.revoke_process_token(&mut proc.token);
        #[cfg(unix)]
        {
            let _ = proc.child.signal(15); // SIGTERM entire process group
        }
        #[cfg(not(unix))]
        {
            let _ = proc.child.start_kill();
        }
        if tokio::time::timeout(GRACEFUL_STOP_TIMEOUT, proc.child.wait())
            .await
            .is_err()
        {
            let _ = Box::into_pin(proc.child.kill()).await;
        }
        if let Some(task) = proc.stderr_task.take() {
            task.abort();
        }
    }

    fn revoke_process_token(&self, token: &mut String) {
        if !token.is_empty() {
            if let Some(gw) = self.deps.gateway.upgrade() {
                let _ = gw.revoke_memory_token(token);
            }
            token.zeroize();
        }
    }

    fn set_state(
        &self,
        state: ExtensionRuntimeState,
        pid: Option<u32>,
        last_error: Option<String>,
    ) {
        let mut snap = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snap.state = state;
        snap.pid = pid;
        snap.last_error = last_error;
    }
}

fn mint_ephemeral_extension_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::rng().fill(&mut bytes);
    let token = format!("om_ext_{}", URL_SAFE_NO_PAD.encode(bytes));
    bytes.zeroize();
    token
}

fn compute_jittered_backoff(attempt: u32) -> Duration {
    let exp = 1_u64
        .checked_shl(attempt.saturating_sub(1).min(10))
        .unwrap_or(u64::MAX);
    let ceiling = BASE_BACKOFF_MS.saturating_mul(exp).min(MAX_BACKOFF_MS);
    let low = ceiling / 2;
    let ms = if ceiling > low {
        rand::rng().random_range(low..=ceiling)
    } else {
        ceiling
    };
    Duration::from_millis(ms)
}

fn spawn_stderr_drain(
    ext_id: String,
    stderr: ChildStderr,
    snapshot: Arc<RwLock<ExtensionSnapshot>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let bounded: String = trimmed.chars().take(MAX_STDERR_LINE_BYTES).collect();
            warn!(extension_id = %ext_id, line = %bounded, "extension stderr");
            let mut snap = snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if snap.stderr_tail.len() >= MAX_STDERR_LINES {
                snap.stderr_tail.pop_front();
            }
            snap.stderr_tail.push_back(bounded);
        }
    })
}
