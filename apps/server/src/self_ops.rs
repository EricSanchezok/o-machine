// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-managed lifecycle supervisor for the co-located `oms-ext-ops` self-administration daemon.
//!
//! Responsibilities:
//! - Resolves `oms-ext-ops` and `om` strictly from explicit config overrides or the sibling
//!   directory of the running `oms` binary (zero version drift, zero accidental `$PATH` pickup in
//!   test harnesses).
//! - Mints two **ephemeral in-memory** bearer tokens (`TokenPolicy::extension` for `ext:ops` and
//!   `TokenPolicy::control_only` for `ops:self`) strictly after startup pairing evaluation, and
//!   revokes + zeroizes both atomically on child exit or daemon shutdown.
//! - Supervises the child process in an OS process group (`CommandWrap` + `KillOnDrop`) with
//!   bounded stderr/stdout pipe draining and jittered crash backoff.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use host::extension::{OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_SOURCE_ID, OMACHINE_EXT_TOKEN};
use host::fs::ensure_secure_dir;
use host::process::{compute_jittered_backoff, spawn_bounded_pipe_drain};
use kernel::Kernel;
use kernel::gateway::{Gateway, TokenPolicy};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use proto::{ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use rand::RngExt as _;
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};
use zeroize::{Zeroize as _, Zeroizing};

use crate::config::SelfOpsSection;
use crate::env::{ExtensionHostEnv, current_exe_dir};
use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;

/// Canonical reserved extension ID owned by host-managed `self-ops` (`ext:ops`).
pub const SELF_OPS_EXTENSION_ID: &str = "ops";
/// Canonical `SourceId` bound to the ephemeral `PlaneAccess::CONTROL_ONLY` token.
pub const SELF_OPS_CONTROL_SOURCE_ID: &str = "ops:self";

const ENV_OPS_CONTROL_TOKEN: &str = "OMACHINE_OPS_CONTROL_TOKEN";
const ENV_OPS_OM_BIN: &str = "OMACHINE_OPS_OM_BIN";
const ENV_OPS_CLI_DIR: &str = "OMACHINE_OPS_CLI_DIR";
const ENV_OPS_EXTENSIONS_DIR: &str = "OMACHINE_OPS_EXTENSIONS_DIR";

const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
const HEALTHY_UPTIME_RESET: Duration = Duration::from_secs(30);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 5;
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PIPE_LINE_BYTES: usize = 512;

/// Non-secret host diagnostic snapshot surfaced to `oms doctor` and `host.doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfOpsDoctorState {
    /// Disabled explicitly via `[self_ops].enabled = false` / `OMACHINE_SELF_OPS=false`.
    Disabled,
    /// Enabled and supervising `oms-ext-ops` + `om`.
    Active {
        /// Resolved path to `oms-ext-ops`.
        ops_bin: PathBuf,
        /// Resolved path to `om`.
        om_bin: PathBuf,
    },
    /// Enabled by default, but co-located sibling binaries are absent in this installation.
    Unavailable {
        /// Human-readable reason why self-ops did not launch.
        reason: String,
    },
}

#[derive(Debug, Clone)]
struct ResolvedBinaries {
    ops_bin: PathBuf,
    om_bin: PathBuf,
}

/// Pre-validated launch plan produced before `ExtensionHost` mounts so `ops` can be reserved in
/// `reserved_external_ids` deterministically prior to startup pairing and TCP serving.
pub(crate) struct PreparedSelfOps {
    resolved: Option<ResolvedBinaries>,
    cli_dir: PathBuf,
    extensions_dir: PathBuf,
    doctor_state: SelfOpsDoctorState,
}

impl PreparedSelfOps {
    /// Evaluates `[self_ops]` config against sibling/explicit executables without mutating disk.
    pub(crate) fn prepare(cfg: &SelfOpsSection, layout: &ServerLayout) -> Result<Self> {
        let cli_dir = layout.self_ops_cli_dir();
        let extensions_dir = layout.extensions_dir().to_path_buf();

        if !cfg.enabled {
            return Ok(Self {
                resolved: None,
                cli_dir,
                extensions_dir,
                doctor_state: SelfOpsDoctorState::Disabled,
            });
        }

        let ops_name = if cfg!(windows) {
            "oms-ext-ops.exe"
        } else {
            "oms-ext-ops"
        };
        let om_name = if cfg!(windows) { "om.exe" } else { "om" };
        let sibling_dir = current_exe_dir();

        let Some(ops_bin) = resolve_binary(
            cfg.ops_bin.as_ref(),
            sibling_dir.as_deref(),
            ops_name,
            "self_ops.ops_bin",
        )?
        else {
            let reason = format!(
                "co-located '{ops_name}' binary not found next to oms (install full core bundle or set self_ops.ops_bin)"
            );
            warn!(reason = %reason, "self-ops enabled but unavailable; continuing without ext:ops");
            return Ok(Self {
                resolved: None,
                cli_dir,
                extensions_dir,
                doctor_state: SelfOpsDoctorState::Unavailable { reason },
            });
        };

        let Some(om_bin) = resolve_binary(
            cfg.om_bin.as_ref(),
            sibling_dir.as_deref(),
            om_name,
            "self_ops.om_bin",
        )?
        else {
            let reason = format!(
                "co-located '{om_name}' binary not found next to oms (install full core bundle or set self_ops.om_bin)"
            );
            warn!(reason = %reason, "self-ops enabled but unavailable; continuing without ext:ops");
            return Ok(Self {
                resolved: None,
                cli_dir,
                extensions_dir,
                doctor_state: SelfOpsDoctorState::Unavailable { reason },
            });
        };

        Ok(Self {
            doctor_state: SelfOpsDoctorState::Active {
                ops_bin: ops_bin.clone(),
                om_bin: om_bin.clone(),
            },
            resolved: Some(ResolvedBinaries { ops_bin, om_bin }),
            cli_dir,
            extensions_dir,
        })
    }

    /// Reserves `ExtensionId("ops")` in `reserved_external_ids` when self-ops is armed, rejecting
    /// collisions with operator-declared external or locally installed `ops` extensions.
    pub(crate) fn reserve_extension_id(
        &self,
        reserved_external_ids: &mut BTreeSet<ExtensionId>,
    ) -> Result<()> {
        if self.resolved.is_none() {
            return Ok(());
        }
        let ops_id = ExtensionId::new(SELF_OPS_EXTENSION_ID)
            .map_err(|err| ServerError::Config(format!("invalid self-ops extension id: {err}")))?;
        if !reserved_external_ids.insert(ops_id.clone()) {
            return Err(ServerError::Config(
                "external extension 'ops' collides with host-managed [self_ops]; disable [self_ops] or choose a distinct extension_id".to_owned(),
            ));
        }
        let local_bundle = self.extensions_dir.join(ops_id.as_str()).join("bundle");
        if local_bundle.is_dir() {
            return Err(ServerError::Config(format!(
                "locally installed extension 'ops' at '{}' collides with host-managed [self_ops]; remove it or disable [self_ops]",
                local_bundle.display()
            )));
        }
        Ok(())
    }

    /// Returns the non-secret diagnostic snapshot for `host.doctor`.
    #[must_use]
    pub(crate) fn doctor_state(&self) -> SelfOpsDoctorState {
        self.doctor_state.clone()
    }

    /// Launches the background `SelfOpsSupervisor` strictly after startup pairing and TCP listen.
    pub(crate) fn start(
        self,
        kernel: &Arc<Kernel>,
        loopback_endpoint: String,
        host_env: ExtensionHostEnv,
    ) -> Result<Option<SelfOpsSupervisor>> {
        let Some(bins) = self.resolved else {
            return Ok(None);
        };

        ensure_secure_dir(&self.cli_dir)?;
        let (stop_tx, stop_rx) = oneshot::channel();
        let gateway = Arc::downgrade(kernel.gateway());
        let task = tokio::spawn(run_supervisor_loop(
            SupervisorLoopArgs {
                gateway,
                loopback_endpoint,
                ops_bin: bins.ops_bin,
                om_bin: bins.om_bin,
                cli_dir: self.cli_dir,
                extensions_dir: self.extensions_dir,
                host_env,
            },
            stop_rx,
        ));

        Ok(Some(SelfOpsSupervisor {
            stop_tx: Some(stop_tx),
            task: Some(task),
        }))
    }
}

/// Live handle to the host-managed `oms-ext-ops` supervisor task owned by [`crate::ServerDaemon`].
pub(crate) struct SelfOpsSupervisor {
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl SelfOpsSupervisor {
    /// Gracefully stops `oms-ext-ops`, revokes both ephemeral tokens, and joins the supervisor loop.
    pub(crate) async fn shutdown(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(GRACEFUL_STOP_TIMEOUT + Duration::from_secs(2), &mut task)
                .await
                .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for SelfOpsSupervisor {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

struct SupervisorLoopArgs {
    gateway: Weak<Gateway>,
    loopback_endpoint: String,
    ops_bin: PathBuf,
    om_bin: PathBuf,
    cli_dir: PathBuf,
    extensions_dir: PathBuf,
    host_env: ExtensionHostEnv,
}

struct ActiveSelfOps {
    child: Box<dyn ChildWrapper>,
    gateway: Weak<Gateway>,
    ext_token: Zeroizing<String>,
    control_token: Zeroizing<String>,
    started_at: Instant,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl ActiveSelfOps {
    fn revoke_tokens(&mut self) {
        revoke_memory_token(&self.gateway, &mut self.ext_token);
        revoke_memory_token(&self.gateway, &mut self.control_token);
    }

    async fn stop_and_cleanup(mut self) {
        let _ = tokio::time::timeout(GRACEFUL_STOP_TIMEOUT, Box::into_pin(self.child.kill())).await;
        self.revoke_tokens();
        if let Some(t) = self.stdout_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
        }
        if let Some(t) = self.stderr_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
        }
    }
}

async fn run_supervisor_loop(args: SupervisorLoopArgs, mut stop_rx: oneshot::Receiver<()>) {
    let mut consecutive_failures = 0_u32;

    loop {
        let mut active = match spawn_once(&args) {
            Ok(proc) => proc,
            Err(reason) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                if consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                    warn!(
                        failures = consecutive_failures,
                        error = %reason,
                        "self-ops supervisor circuit breaker tripped; stopping retries"
                    );
                    return;
                }
                let delay =
                    compute_jittered_backoff(consecutive_failures, BASE_BACKOFF_MS, MAX_BACKOFF_MS);
                warn!(
                    failures = consecutive_failures,
                    retry_ms = delay.as_millis(),
                    error = %reason,
                    "failed to spawn oms-ext-ops; backing off"
                );
                tokio::select! {
                    _ = &mut stop_rx => return,
                    () = tokio::time::sleep(delay) => continue,
                }
            }
        };

        let exit_res = tokio::select! {
            biased;
            _ = &mut stop_rx => {
                active.stop_and_cleanup().await;
                info!("host-managed oms-ext-ops stopped cleanly");
                return;
            }
            res = wait_child_exit(active.child.as_mut()) => res,
        };

        let ran_for = active.started_at.elapsed();
        active.revoke_tokens();
        if let Some(t) = active.stdout_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
        }
        if let Some(t) = active.stderr_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
        }

        if ran_for >= HEALTHY_UPTIME_RESET {
            consecutive_failures = 0;
        }
        consecutive_failures = consecutive_failures.saturating_add(1);
        if consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
            warn!(
                failures = consecutive_failures,
                exit = ?exit_res,
                "oms-ext-ops crashed repeatedly; circuit breaker tripped"
            );
            return;
        }
        let delay = compute_jittered_backoff(consecutive_failures, BASE_BACKOFF_MS, MAX_BACKOFF_MS);
        warn!(
            failures = consecutive_failures,
            retry_ms = delay.as_millis(),
            exit = ?exit_res,
            "oms-ext-ops exited unexpectedly; restarting after backoff"
        );
        tokio::select! {
            _ = &mut stop_rx => return,
            () = tokio::time::sleep(delay) => {}
        }
    }
}

fn spawn_once(args: &SupervisorLoopArgs) -> std::result::Result<ActiveSelfOps, String> {
    let Some(gw) = args.gateway.upgrade() else {
        return Err("gateway dropped before spawning oms-ext-ops".to_owned());
    };

    let perms = build_self_ops_permissions()?;
    let mut ext_token = mint_ephemeral_token("om_selfops_ext_");
    let mut control_token = mint_ephemeral_token("om_selfops_ctl_");

    let ext_policy = TokenPolicy::extension(perms).with_label("host-self-ops");
    let control_source = SourceId::new(SELF_OPS_CONTROL_SOURCE_ID)
        .map_err(|err| format!("invalid self-ops control source_id: {err}"))?;
    let control_policy =
        TokenPolicy::control_only(control_source).with_label("host-self-ops-control");

    if let Err(err) = gw.set_memory_token(ext_token.as_str(), ext_policy) {
        ext_token.zeroize();
        control_token.zeroize();
        return Err(format!(
            "failed to register self-ops extension token: {err}"
        ));
    }
    if let Err(err) = gw.set_memory_token(control_token.as_str(), control_policy) {
        let _ = gw.revoke_memory_token(ext_token.as_str());
        ext_token.zeroize();
        control_token.zeroize();
        return Err(format!("failed to register self-ops control token: {err}"));
    }

    let mut cmd = Command::new(&args.ops_bin);
    cmd.current_dir(&args.cli_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();

    let baseline = args.host_env.env_for_extension(&[]);
    cmd.envs(baseline);
    cmd.env(OMACHINE_EXT_ENDPOINT, &args.loopback_endpoint);
    cmd.env(OMACHINE_EXT_TOKEN, ext_token.as_str());
    cmd.env(
        OMACHINE_EXT_SOURCE_ID,
        format!("ext:{SELF_OPS_EXTENSION_ID}"),
    );
    cmd.env(ENV_OPS_CONTROL_TOKEN, control_token.as_str());
    cmd.env(ENV_OPS_OM_BIN, &args.om_bin);
    cmd.env(ENV_OPS_CLI_DIR, &args.cli_dir);
    cmd.env(ENV_OPS_EXTENSIONS_DIR, &args.extensions_dir);

    let mut wrapped = CommandWrap::from(cmd);
    #[cfg(unix)]
    wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    wrapped.wrap(process_wrap::tokio::JobObject);
    wrapped.wrap(KillOnDrop);

    match wrapped.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            info!(
                pid = ?pid,
                ops_bin = %args.ops_bin.display(),
                om_bin = %args.om_bin.display(),
                "spawned host-managed oms-ext-ops"
            );
            let stdout_task = child.stdout().take().map(|stdout| {
                spawn_bounded_pipe_drain(
                    SELF_OPS_EXTENSION_ID.to_owned(),
                    "stdout",
                    stdout,
                    None,
                    MAX_PIPE_LINE_BYTES,
                )
            });
            let stderr_task = child.stderr().take().map(|stderr| {
                spawn_bounded_pipe_drain(
                    SELF_OPS_EXTENSION_ID.to_owned(),
                    "stderr",
                    stderr,
                    None,
                    MAX_PIPE_LINE_BYTES,
                )
            });
            Ok(ActiveSelfOps {
                child,
                gateway: Weak::clone(&args.gateway),
                ext_token,
                control_token,
                started_at: Instant::now(),
                stdout_task,
                stderr_task,
            })
        }
        Err(err) => {
            let _ = gw.revoke_memory_token(ext_token.as_str());
            let _ = gw.revoke_memory_token(control_token.as_str());
            ext_token.zeroize();
            control_token.zeroize();
            Err(format!(
                "failed to spawn '{}': {err}",
                args.ops_bin.display()
            ))
        }
    }
}

fn build_self_ops_permissions() -> std::result::Result<ExtensionPermissions, String> {
    let ext_id = ExtensionId::new(SELF_OPS_EXTENSION_ID)
        .map_err(|err| format!("invalid self-ops extension id: {err}"))?;
    let mut perms = ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(UpcallKind::Capability);
    perms.upcalls.insert(UpcallKind::Skill);
    perms.syscalls.insert(SyscallScope::Storage);
    perms.validate()?;
    Ok(perms)
}

fn resolve_binary(
    explicit: Option<&PathBuf>,
    sibling_dir: Option<&std::path::Path>,
    default_name: &str,
    field_name: &str,
) -> Result<Option<PathBuf>> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(Some(path.clone()));
        }
        return Err(ServerError::Config(format!(
            "configured {field_name} '{}' does not exist or is not a file",
            path.display()
        )));
    }
    if let Some(dir) = sibling_dir {
        let candidate = dir.join(default_name);
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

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

fn revoke_memory_token(gateway: &Weak<Gateway>, token: &mut Zeroizing<String>) {
    if !token.is_empty() {
        if let Some(gw) = gateway.upgrade() {
            let _ = gw.revoke_memory_token(token.as_str());
        }
        token.zeroize();
    }
}

fn mint_ephemeral_token(prefix: &str) -> Zeroizing<String> {
    let mut bytes = [0_u8; 32];
    rand::rng().fill(&mut bytes);
    let token = Zeroizing::new(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)));
    bytes.zeroize();
    token
}
