// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-track opt-in lifecycle manager for Homie's bundled `oms-ext-workspace` sidecar.
//!
//! When explicitly enabled by the user:
//! 1. Derives a deterministic, valid `ExtensionId` (`ws-homie-<host-slug>`, `1..=30` `[a-z0-9-]`).
//! 2. Builds least-privilege [`ExtensionPermissions`] matching `omachine/workspace`'s manifest.
//! 3. Mints (or reuses) a dedicated `0600` sidecar bearer token via `tokens().create`.
//! 4. Spawns `oms-ext-workspace serve --endpoint ... --token-file ... --source ext:<id> --workdir ...`
//!    with `kill_on_drop(true)` and clean teardown on disable or app shutdown.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use host::fs::ensure_secure_dir;
use proto::ExtensionId;
use proto::cancel::CancelToken;
use proto::hook::HookPoint;
use proto::permissions::{CreateTokenRequest, ExtensionPermissions, SyscallScope, UpcallKind};
use sdk::{ClientConfig, OMachineClient};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{ChildStderr, Command};
use tokio::task::JoinHandle;

use crate::contract::{
    HomieEvent, LocalWorkspaceState, LocalWorkspaceStatus, WorkspaceConfigureInput,
};
use crate::error::{HomieError, Result};
use crate::runtime::{HomieRuntime, SharedRuntime};
use crate::store::{HomieStore, PersistedSettings, SETTINGS_SCHEMA_VERSION, StoredToken};

/// Canonical executable filename for the bundled workspace sidecar binary.
#[cfg(windows)]
pub const WORKSPACE_SIDECAR_BINARY: &str = "oms-ext-workspace.exe";
/// Canonical executable filename for the bundled workspace sidecar binary.
#[cfg(not(windows))]
pub const WORKSPACE_SIDECAR_BINARY: &str = "oms-ext-workspace";

const MAX_EXTENSION_ID_LEN: usize = 30;
const EXTENSION_ID_PREFIX: &str = "ws-homie-";
const MAX_STDERR_TAIL_LINES: usize = 16;
const MAX_STDERR_LINE_CHARS: usize = 256;
const STDERR_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Derives a valid, deterministic [`ExtensionId`] (`ws-homie-<slug>`, `1..=30` `[a-z0-9-]`) from
/// a host or machine hint.
pub fn derive_workspace_extension_id(hint: &str) -> Result<ExtensionId> {
    let mut slug = String::new();
    let max_slug_len = MAX_EXTENSION_ID_LEN.saturating_sub(EXTENSION_ID_PREFIX.len());
    for ch in hint.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= max_slug_len {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    let final_slug = if trimmed.is_empty() { "local" } else { trimmed };
    let candidate = format!("{EXTENSION_ID_PREFIX}{final_slug}");
    ExtensionId::new(candidate).map_err(|err| {
        HomieError::InvalidArgument(format!("invalid workspace extension_id: {err}"))
    })
}

/// Builds the exact least-privilege [`ExtensionPermissions`] required by `omachine/workspace`
/// (`extension.toml` v2: `upcalls = [capability, hook, control, signal]`, `hook_points =
/// [before_infer]`, `control_provide = [<id>]`, `signal_emit = [<id>]`, `syscalls = [storage,
/// skills, capability_invoke]`).
pub fn build_workspace_permissions(extension_id: &ExtensionId) -> ExtensionPermissions {
    let ns = extension_id.as_str().to_owned();
    let mut perms = ExtensionPermissions::minimal(extension_id.clone());
    perms.upcalls = BTreeSet::from([
        UpcallKind::Capability,
        UpcallKind::Hook,
        UpcallKind::Control,
        UpcallKind::Signal,
    ]);
    perms.hook_points = BTreeSet::from([HookPoint::BeforeInfer]);
    perms.control_provide = BTreeSet::from([ns.clone()]);
    perms.signal_emit = BTreeSet::from([ns]);
    perms.syscalls = BTreeSet::from([
        SyscallScope::Storage,
        SyscallScope::Skills,
        SyscallScope::CapabilityInvoke,
    ]);
    perms
}

/// Resolves the `oms-ext-workspace` sidecar binary path from an explicit override or sibling
/// directory next to `current_exe_dir`.
pub fn resolve_workspace_binary(
    explicit_override: Option<&Path>,
    current_exe_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(explicit) = explicit_override {
        if explicit.is_file() {
            return Ok(explicit.to_path_buf());
        }
        return Err(HomieError::WorkspaceBinaryMissing(format!(
            "configured OMACHINE_HOMIE_WORKSPACE_BIN '{}' does not exist",
            explicit.display()
        )));
    }
    if let Some(dir) = current_exe_dir {
        let sibling = dir.join(WORKSPACE_SIDECAR_BINARY);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    Err(HomieError::WorkspaceBinaryMissing(format!(
        "'{WORKSPACE_SIDECAR_BINARY}' was not found beside the Homie executable; set OMACHINE_HOMIE_WORKSPACE_BIN to test a local build"
    )))
}

/// Supervised child-process holder for Homie's optional bundled `oms-ext-workspace` sidecar.
#[derive(Debug, Default)]
pub struct WorkspaceSupervisor {
    generation: Arc<AtomicU64>,
    stop_cancel: Option<CancelToken>,
    watcher: Option<JoinHandle<()>>,
    state: LocalWorkspaceState,
}

impl WorkspaceSupervisor {
    /// Returns a snapshot of the current sidecar posture.
    pub fn state(&self) -> LocalWorkspaceState {
        self.state.clone()
    }

    /// Ensures a least-privilege `0600` sidecar token exists for `machine_name` and `extension_id`
    /// with all currently required permissions, verifying any cached disk token via `token.whoami`
    /// and automatically minting (and revoking the superseded token) when missing, revoked, or
    /// missing newly required scopes such as `capability_invoke`.
    pub async fn ensure_sidecar_token(
        store: &HomieStore,
        client: &OMachineClient,
        machine_name: &str,
        extension_id: &ExtensionId,
        allow_insecure_http: bool,
    ) -> Result<PathBuf> {
        let desired_perms = build_workspace_permissions(extension_id);
        let mut stale_token_id: Option<String> = None;

        if let Some((existing_path, existing_token)) =
            store.existing_workspace_token(machine_name)?
        {
            let mut probe_cfg =
                ClientConfig::with_endpoints(client.endpoints(), existing_token.as_str());
            probe_cfg.allow_insecure_http = allow_insecure_http;
            if let Ok(probe) = OMachineClient::new(probe_cfg)
                && let Ok(info) = probe.tokens().whoami().await
            {
                let scopes_ok = info.source_id == extension_id.source_id()
                    && info.extension.as_ref().is_some_and(|live| {
                        desired_perms.upcalls.is_subset(&live.upcalls)
                            && desired_perms.syscalls.is_subset(&live.syscalls)
                            && desired_perms.hook_points.is_subset(&live.hook_points)
                            && desired_perms
                                .control_provide
                                .is_subset(&live.control_provide)
                            && desired_perms.signal_emit.is_subset(&live.signal_emit)
                    });
                if scopes_ok {
                    return Ok(existing_path);
                }
                stale_token_id = Some(info.token_id);
            }
        }

        let mut req = CreateTokenRequest::extension(desired_perms);
        req.label = Some(format!("Homie Workspace ({machine_name})"));
        let created = client.tokens().create(&req).await?;
        let stored = StoredToken::new(created.token.as_str())?;
        let saved_path =
            store.save_workspace_token(machine_name, extension_id.as_str(), &stored)?;
        if let Some(old_id) = stale_token_id {
            let _ = client.tokens().revoke(&old_id).await;
        }
        Ok(saved_path)
    }

    /// Starts (or restarts) the bundled `oms-ext-workspace` sidecar bound strictly to `root_dir`,
    /// piping stderr into tracing + a bounded diagnostic ring and watching for unexpected exits.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start(
        &mut self,
        shared: &Arc<SharedRuntime>,
        client: &OMachineClient,
        session_generation: u64,
        machine_name: &str,
        endpoints: &[String],
        allow_insecure_http: bool,
        extension_id: &ExtensionId,
        root_dir: &Path,
        binary_override: Option<&Path>,
        exe_dir: Option<&Path>,
    ) -> Result<LocalWorkspaceState> {
        self.stop().await;

        let ext_id_str = extension_id.as_str().to_owned();
        let root_dir_str = root_dir.display().to_string();
        self.state = LocalWorkspaceState {
            enabled: true,
            status: LocalWorkspaceStatus::Starting,
            extension_id: Some(ext_id_str.clone()),
            root_dir: Some(root_dir_str.clone()),
            last_error: None,
        };
        shared.write_state().workspace_state = self.state.clone();
        shared.emit(HomieEvent::WorkspaceChanged(self.state.clone()));

        // Resolve the local sidecar binary FIRST so we never mint an orphaned server token
        // when `oms-ext-workspace` is missing.
        let binary = match resolve_workspace_binary(binary_override, exe_dir) {
            Ok(path) => path,
            Err(err) => {
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if let Err(msg) =
            prepare_workspace_root_dir(root_dir, shared.store.layout().default_workspace_dir())
        {
            return Err(self.fail_state(msg));
        }

        let token_path = match Self::ensure_sidecar_token(
            &shared.store,
            client,
            machine_name,
            extension_id,
            allow_insecure_http,
        )
        .await
        {
            Ok(path) => path,
            Err(err) => {
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        if !shared.is_current_session(session_generation) {
            self.state = LocalWorkspaceState::default();
            return Err(HomieError::NotConnected);
        }

        let mut cmd = build_sidecar_command(
            &binary,
            endpoints,
            &token_path,
            extension_id,
            root_dir,
            allow_insecure_http,
        );

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let msg = format!("failed to launch '{}': {err}", binary.display());
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(msg.clone());
                return Err(HomieError::Workspace(msg));
            }
        };

        let run_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let stop_cancel = CancelToken::new();
        let stderr_tail: Arc<Mutex<VecDeque<String>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_TAIL_LINES)));
        let stderr_task = child
            .stderr
            .take()
            .map(|pipe| spawn_stderr_collector(pipe, ext_id_str.clone(), Arc::clone(&stderr_tail)));

        self.state.status = LocalWorkspaceStatus::Running;
        self.state.last_error = None;
        // Publish `Running` BEFORE spawning the exit watcher so an immediate child exit's
        // `Error` state and `WorkspaceChanged(Error)` event can never be clobbered or reordered.
        shared.write_state().workspace_state = self.state.clone();
        shared.emit(HomieEvent::WorkspaceChanged(self.state.clone()));

        let watcher = spawn_exit_watcher(
            child,
            stderr_task,
            stderr_tail,
            stop_cancel.clone(),
            Arc::clone(&self.generation),
            run_gen,
            Arc::downgrade(shared),
            ext_id_str,
            root_dir_str,
        );

        self.stop_cancel = Some(stop_cancel);
        self.watcher = Some(watcher);
        Ok(self.state.clone())
    }

    /// Gracefully terminates any running sidecar child process, reaps its watcher task, and marks
    /// state disabled without emitting spurious exit errors.
    pub async fn stop(&mut self) -> LocalWorkspaceState {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(cancel) = self.stop_cancel.take() {
            cancel.cancel();
        }
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.await;
        }
        self.state.enabled = false;
        self.state.status = LocalWorkspaceStatus::Disabled;
        self.state.last_error = None;
        self.state.clone()
    }

    fn fail_state(&mut self, message: String) -> HomieError {
        self.state.status = LocalWorkspaceStatus::Error;
        self.state.last_error = Some(message.clone());
        HomieError::Workspace(message)
    }
}

fn build_sidecar_command(
    binary: &Path,
    endpoints: &[String],
    token_path: &Path,
    extension_id: &ExtensionId,
    root_dir: &Path,
    allow_insecure_http: bool,
) -> Command {
    let mut cmd = Command::new(binary);
    cmd.arg("serve")
        .arg("--endpoint")
        .arg(endpoints.join(","))
        .arg("--token-file")
        .arg(token_path)
        .arg("--source")
        .arg(extension_id.source_id().as_str())
        .arg("--workdir")
        .arg(root_dir)
        .arg("--sandbox")
        .arg("auto")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if allow_insecure_http {
        cmd.arg("--allow-insecure-http");
    }
    cmd
}

fn spawn_stderr_collector(
    stderr: ChildStderr,
    extension_id: String,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(raw)) = lines.next_line().await {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let clipped: String = trimmed.chars().take(MAX_STDERR_LINE_CHARS).collect();
            tracing::warn!(
                target: "homie::workspace_sidecar",
                extension_id = %extension_id,
                line = %clipped,
                "oms-ext-workspace"
            );
            let mut guard = tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= MAX_STDERR_TAIL_LINES {
                guard.pop_front();
            }
            guard.push_back(clipped);
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_exit_watcher(
    mut child: tokio::process::Child,
    mut stderr_task: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stop_cancel: CancelToken,
    generation: Arc<AtomicU64>,
    my_gen: u64,
    shared_weak: Weak<SharedRuntime>,
    extension_id: String,
    root_dir: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            biased;
            () = stop_cancel.cancelled() => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                }
            }
            exit_res = child.wait() => {
                if let Some(ref mut handle) = stderr_task {
                    let _ = tokio::time::timeout(STDERR_FLUSH_TIMEOUT, handle).await;
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                }
                if generation.load(Ordering::Acquire) != my_gen {
                    return;
                }
                let diagnostic = format_exit_diagnostic(&exit_res, &stderr_tail);
                tracing::warn!(
                    extension_id = %extension_id,
                    diagnostic = %diagnostic,
                    "local workspace sidecar exited unexpectedly"
                );
                let Some(shared) = shared_weak.upgrade() else {
                    return;
                };
                let err_state = {
                    let mut guard = shared.write_state();
                    if generation.load(Ordering::Acquire) != my_gen {
                        return;
                    }
                    let next = LocalWorkspaceState {
                        enabled: guard.workspace_prefs.enabled,
                        status: LocalWorkspaceStatus::Error,
                        extension_id: Some(extension_id),
                        root_dir: Some(root_dir),
                        last_error: Some(diagnostic),
                    };
                    guard.workspace_state = next.clone();
                    next
                };
                shared.emit(HomieEvent::WorkspaceChanged(err_state));
            }
        }
    })
}

fn format_exit_diagnostic(
    exit_res: &std::io::Result<ExitStatus>,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
) -> String {
    let lines = stderr_tail
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let preferred = lines
        .iter()
        .rev()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            (lower.contains("panicked")
                || lower.contains("error")
                || lower.contains("failed")
                || lower.contains("could not")
                || lower.contains("unauthorized")
                || lower.contains("refused"))
                && !lower.contains("stopped cleanly")
        })
        .or_else(|| {
            lines
                .iter()
                .rev()
                .find(|line| !line.to_ascii_lowercase().contains("stopped cleanly"))
        })
        .cloned();
    drop(lines);

    match (preferred, exit_res) {
        (Some(detail), Ok(status)) => format!("oms-ext-workspace exited ({status}): {detail}"),
        (Some(detail), Err(_)) => format!("oms-ext-workspace exited: {detail}"),
        (None, Ok(status)) => format!("oms-ext-workspace exited unexpectedly ({status})"),
        (None, Err(err)) => format!("failed to monitor oms-ext-workspace: {err}"),
    }
}

impl HomieRuntime {
    /// Returns the current [`LocalWorkspaceState`].
    pub fn workspace_snapshot(&self) -> LocalWorkspaceState {
        self.shared.read_state().workspace_state.clone()
    }

    /// Enables, disables, or retargets Homie's optional bundled `oms-ext-workspace` sidecar,
    /// persisting the user's opt-in preference to `settings.toml`.
    pub async fn configure_workspace(
        &self,
        input: &WorkspaceConfigureInput,
    ) -> Result<LocalWorkspaceState> {
        let normalized_root = input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Validate and persist to `settings.toml` BEFORE mutating in-memory preferences.
        let persisted_doc = {
            let guard = self.shared.read_state();
            let mut next_ws = guard.workspace_prefs.clone();
            next_ws.enabled = input.enabled;
            if input.root_dir.is_some() {
                next_ws.root_dir.clone_from(&normalized_root);
            }
            PersistedSettings {
                schema_version: SETTINGS_SCHEMA_VERSION,
                preferences: guard.preferences.clone(),
                local_workspace: next_ws,
            }
        };
        self.shared.store.save_settings(&persisted_doc)?;
        self.shared.write_state().workspace_prefs = persisted_doc.local_workspace.clone();

        if !input.enabled {
            let ws_state = {
                let mut ws = self.shared.workspace.lock().await;
                let ws_state = ws.stop().await;
                self.shared.write_state().workspace_state = ws_state.clone();
                ws_state
            };
            self.shared
                .emit(HomieEvent::WorkspaceChanged(ws_state.clone()));
            return Ok(ws_state);
        }

        let effective_root = persisted_doc.local_workspace.root_dir.as_deref();
        self.start_workspace_if_connected(effective_root).await
    }

    pub(crate) async fn start_workspace_if_connected(
        &self,
        configured_root: Option<&str>,
    ) -> Result<LocalWorkspaceState> {
        let session = self.active_session()?;
        let loaded = self.shared.store.load_machine(&session.machine_name)?;
        let extension_id = match loaded.profile.workspace_extension_id {
            Some(ref saved) => ExtensionId::new(saved.clone()).map_err(|err| {
                HomieError::Store(format!("corrupt workspace_extension_id '{saved}': {err}"))
            })?,
            None => derive_workspace_extension_id(&session.machine_name)?,
        };
        let root_dir = configured_root
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || {
                    self.shared
                        .store
                        .layout()
                        .default_workspace_dir()
                        .to_path_buf()
                },
                PathBuf::from,
            );
        let endpoints = session.client.endpoints();

        let (result, err_state) = {
            let mut ws = self.shared.workspace.lock().await;
            let res = ws
                .start(
                    &self.shared,
                    &session.client,
                    session.generation,
                    &session.machine_name,
                    &endpoints,
                    session.allow_insecure_http,
                    &extension_id,
                    &root_dir,
                    self.shared.workspace_bin_override.as_deref(),
                    self.shared.current_exe_dir.as_deref(),
                )
                .await;
            let err_state = if res.is_err() && self.shared.is_current_session(session.generation) {
                let latest = ws.state();
                self.shared.write_state().workspace_state = latest.clone();
                Some(latest)
            } else {
                None
            };
            (res, err_state)
        };
        if let Some(state) = err_state {
            self.shared.emit(HomieEvent::WorkspaceChanged(state));
        }
        result
    }
}

fn prepare_workspace_root_dir(
    root_dir: &Path,
    default_dir: &Path,
) -> std::result::Result<(), String> {
    if root_dir == default_dir {
        ensure_secure_dir(root_dir)
            .map_err(|err| format!("failed to prepare default workspace directory: {err}"))
    } else if root_dir.exists() {
        if !root_dir.is_dir() {
            return Err(format!(
                "configured workspace path '{}' is not a directory",
                root_dir.display()
            ));
        }
        Ok(())
    } else {
        std::fs::create_dir_all(root_dir)
            .map_err(|err| format!("failed to create workspace directory: {err}"))
    }
}
