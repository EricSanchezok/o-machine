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

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use host::fs::ensure_secure_dir;
use proto::ExtensionId;
use proto::hook::HookPoint;
use proto::permissions::{CreateTokenRequest, ExtensionPermissions, SyscallScope, UpcallKind};
use sdk::OMachineClient;
use tokio::process::{Child, Command};

use crate::contract::{
    HomieEvent, LocalWorkspaceState, LocalWorkspaceStatus, WorkspaceConfigureInput,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::store::{HomieStore, PersistedSettings, SETTINGS_SCHEMA_VERSION, StoredToken};

/// Canonical executable filename for the bundled workspace sidecar binary.
#[cfg(windows)]
pub const WORKSPACE_SIDECAR_BINARY: &str = "oms-ext-workspace.exe";
/// Canonical executable filename for the bundled workspace sidecar binary.
#[cfg(not(windows))]
pub const WORKSPACE_SIDECAR_BINARY: &str = "oms-ext-workspace";

const MAX_EXTENSION_ID_LEN: usize = 30;
const EXTENSION_ID_PREFIX: &str = "ws-homie-";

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
/// skills]`).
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
    perms.syscalls = BTreeSet::from([SyscallScope::Storage, SyscallScope::Skills]);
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
    child: Option<Child>,
    state: LocalWorkspaceState,
}

impl WorkspaceSupervisor {
    /// Returns a snapshot of the current sidecar posture.
    pub fn state(&self) -> LocalWorkspaceState {
        self.state.clone()
    }

    /// Reconciles child liveness if a previously started process exited unexpectedly.
    pub fn poll_child_exit(&mut self) -> Option<LocalWorkspaceState> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error =
                    Some(format!("oms-ext-workspace exited unexpectedly ({status})"));
                Some(self.state.clone())
            }
            Ok(None) => None,
            Err(err) => {
                self.child = None;
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(format!("failed to poll sidecar status: {err}"));
                Some(self.state.clone())
            }
        }
    }

    /// Ensures a least-privilege `0600` sidecar token exists for `machine_name` and `extension_id`,
    /// minting a fresh token on `oms` via `tokens().create` when missing.
    pub async fn ensure_sidecar_token(
        store: &HomieStore,
        client: &OMachineClient,
        machine_name: &str,
        extension_id: &ExtensionId,
    ) -> Result<PathBuf> {
        if let Some(existing) = store.existing_workspace_token_path(machine_name)? {
            return Ok(existing);
        }
        let perms = build_workspace_permissions(extension_id);
        let mut req = CreateTokenRequest::extension(perms);
        req.label = Some(format!("Homie Workspace ({machine_name})"));
        let created = client.tokens().create(&req).await?;
        let stored = StoredToken::new(created.token.as_str())?;
        store.save_workspace_token(machine_name, extension_id.as_str(), &stored)
    }

    /// Starts (or restarts) the bundled `oms-ext-workspace` sidecar bound strictly to `root_dir`.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        &mut self,
        store: &HomieStore,
        client: &OMachineClient,
        machine_name: &str,
        endpoints: &[String],
        allow_insecure_http: bool,
        extension_id: &ExtensionId,
        root_dir: &Path,
        binary_override: Option<&Path>,
        exe_dir: Option<&Path>,
    ) -> Result<LocalWorkspaceState> {
        self.stop().await;

        self.state = LocalWorkspaceState {
            enabled: true,
            status: LocalWorkspaceStatus::Starting,
            extension_id: Some(extension_id.as_str().to_owned()),
            root_dir: Some(root_dir.display().to_string()),
            last_error: None,
        };

        ensure_secure_dir(root_dir).map_err(|err| {
            self.fail_state(format!("failed to prepare workspace directory: {err}"))
        })?;

        let token_path =
            match Self::ensure_sidecar_token(store, client, machine_name, extension_id).await {
                Ok(path) => path,
                Err(err) => {
                    self.state.status = LocalWorkspaceStatus::Error;
                    self.state.last_error = Some(err.to_string());
                    return Err(err);
                }
            };

        let binary = match resolve_workspace_binary(binary_override, exe_dir) {
            Ok(path) => path,
            Err(err) => {
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(err.to_string());
                return Err(err);
            }
        };

        let endpoint_csv = endpoints.join(",");
        let mut cmd = Command::new(&binary);
        cmd.arg("serve")
            .arg("--endpoint")
            .arg(endpoint_csv)
            .arg("--token-file")
            .arg(&token_path)
            .arg("--source")
            .arg(extension_id.source_id().as_str())
            .arg("--workdir")
            .arg(root_dir)
            .arg("--sandbox")
            .arg("auto")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if allow_insecure_http {
            cmd.arg("--allow-insecure-http");
        }

        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let msg = format!("failed to launch '{}': {err}", binary.display());
                self.state.status = LocalWorkspaceStatus::Error;
                self.state.last_error = Some(msg.clone());
                return Err(HomieError::Workspace(msg));
            }
        };

        self.child = Some(child);
        self.state.status = LocalWorkspaceStatus::Running;
        self.state.last_error = None;
        Ok(self.state.clone())
    }

    /// Gracefully terminates any running sidecar child process and marks state disabled.
    pub async fn stop(&mut self) -> LocalWorkspaceState {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = child.wait().await;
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

        let persisted_doc = {
            let mut guard = self.shared.write_state();
            guard.workspace_prefs.enabled = input.enabled;
            if input.root_dir.is_some() {
                guard.workspace_prefs.root_dir.clone_from(&normalized_root);
            }
            PersistedSettings {
                schema_version: SETTINGS_SCHEMA_VERSION,
                preferences: guard.preferences.clone(),
                local_workspace: guard.workspace_prefs.clone(),
            }
        };
        self.shared.store.save_settings(&persisted_doc)?;

        if !input.enabled {
            let ws_state = {
                let mut ws = self.shared.workspace.lock().await;
                ws.stop().await
            };
            self.shared.write_state().workspace_state = ws_state.clone();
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

        let (result, latest_state) = {
            let mut ws = self.shared.workspace.lock().await;
            let res = ws
                .start(
                    &self.shared.store,
                    &session.client,
                    &session.machine_name,
                    &endpoints,
                    session.allow_insecure_http,
                    &extension_id,
                    &root_dir,
                    self.shared.workspace_bin_override.as_deref(),
                    self.shared.current_exe_dir.as_deref(),
                )
                .await;
            (res, ws.state())
        };
        self.shared.write_state().workspace_state = latest_state.clone();
        self.shared.emit(HomieEvent::WorkspaceChanged(latest_state));
        result
    }
}
