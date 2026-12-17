// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`McpManager`] orchestrating dynamic MCP server persistence (`StateStore` Syscalls),
//! host `0600` credential storage ([`McpSecretVault`]), per-server supervisors, headless OAuth 2.1,
//! and Extension Plane Upcall #1 (`Capability`) + Upcall #4 (`Control` `"mcp.*"`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::{
    CapabilityOutput, ControlActionSpec, ControlServiceSpec, ExtensionConfigSnapshot, SignalSpec,
    Value,
};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tracing::{info, warn};

use crate::config::McpRuntimeConfig;
use crate::contract::{
    CONTROL_AUTH_BEGIN, CONTROL_AUTH_COMPLETE, CONTROL_AUTH_REVOKE, CONTROL_DELETE, CONTROL_EXPORT,
    CONTROL_GET, CONTROL_LIST, CONTROL_PATCH, CONTROL_PIN_ACCEPT, CONTROL_PUT, CONTROL_RECONNECT,
    CONTROL_SET_ENABLED, CONTROL_STATUS, CONTROL_TEST_CONFIG, MCP_CONTROL_NAMESPACE,
    MCP_STATE_PREFIX, McpAttentionItem, McpAuthBeginRequest, McpAuthBeginResult,
    McpAuthCompleteRequest, McpAuthCompleteResult, McpConfigTestReport, McpDeleteResult, McpError,
    McpExportEntry, McpExportRequest, McpExportResponse, McpPinStatus, McpPutResult,
    McpRevokeAuthResult, McpSecretUpdate, McpServerDetail, McpServerPatchRequest, McpServerSpec,
    McpServerState, McpServerSummary, McpStatusCounts, McpStatusReport, Result,
    SIGNAL_CATALOG_CHANGED, SIGNAL_SERVER_CHANGED, SIGNAL_SERVER_STATE_CHANGED, apply_server_patch,
    render_export_manifest, validate_secret_update, validate_server_spec,
};
use crate::host_port::{GatewayMcpHostPort, SecretVaultStore};
use crate::oauth::PendingAuthRegistry;
use crate::supervisor::{
    MountedGroupRegistry, MountedSkillRegistry, ServerHandle, StoredServerRecord,
    SupervisorCommand, SupervisorDeps, spawn_server_supervisor,
};
use crate::vault::{McpEnvSnapshot, McpSecretVault};

const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(25);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(6);

/// Runtime wiring configuration for [`McpManager`].
#[derive(Debug, Clone)]
pub struct McpManagerConfig {
    /// Sandboxed agent `workspace/` directory used as the default `cwd` for `stdio` MCP servers.
    pub workspace_dir: PathBuf,
    /// Sandboxed child-process environment snapshot (`safe baseline` + non-`OMACHINE_*` placeholders).
    pub env: McpEnvSnapshot,
    /// Optional sub-second handshake/discovery timeout override (`None` uses
    /// [`McpRuntimeConfig::handshake_timeout`]).
    pub handshake_timeout_override: Option<Duration>,
}

/// Standalone extension runtime owning all supervised MCP server connections and implementing
/// [`ExtensionHandler`] for Extension Plane `Capability` + `Control` (`mcp.*`) Upcalls.
pub struct McpManager {
    host: Arc<GatewayMcpHostPort>,
    mounted: Arc<MountedGroupRegistry>,
    mounted_skills: Arc<MountedSkillRegistry>,
    vault: Arc<McpSecretVault>,
    env: Arc<McpEnvSnapshot>,
    workspace_dir: PathBuf,
    runtime_config: Arc<RwLock<McpRuntimeConfig>>,
    handshake_timeout_override: Option<Duration>,
    config_revision: AtomicU64,
    oauth: Arc<PendingAuthRegistry>,
    op_lock: Mutex<()>,
    servers: RwLock<BTreeMap<String, ServerHandle>>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("McpManager")
            .field("source_id", self.host.source_id())
            .field("workspace_dir", &self.workspace_dir)
            .field("config_revision", &self.config_revision())
            .field("server_count", &count)
            .finish_non_exhaustive()
    }
}

impl McpManager {
    /// Creates a new [`McpManager`] backed by `host` and `config`.
    #[must_use]
    pub fn new(host: Arc<GatewayMcpHostPort>, config: McpManagerConfig) -> Self {
        let vault_store: Arc<dyn SecretVaultStore> = host.clone();
        let vault = Arc::new(McpSecretVault::new(vault_store));
        Self {
            host,
            mounted: Arc::new(MountedGroupRegistry::new()),
            mounted_skills: Arc::new(MountedSkillRegistry::new()),
            vault,
            env: Arc::new(config.env),
            workspace_dir: config.workspace_dir,
            runtime_config: Arc::new(RwLock::new(McpRuntimeConfig::default())),
            handshake_timeout_override: config.handshake_timeout_override,
            config_revision: AtomicU64::new(0),
            oauth: Arc::new(PendingAuthRegistry::new()),
            op_lock: Mutex::new(()),
            servers: RwLock::new(BTreeMap::new()),
        }
    }

    /// Declares all 14 self-described `mcp.*` Control Plane actions with JSON Schema inputs.
    #[must_use]
    pub fn control_services() -> Vec<ControlServiceSpec> {
        let mut spec = ControlServiceSpec::new(MCP_CONTROL_NAMESPACE)
            .with_description(
                "MCP server lifecycle, partial patching, redacted export, tool-pinning, and headless OAuth 2.1 management",
            )
            .with_actions(build_control_actions());
        spec.interface =
            proto::InterfaceContract::new(MCP_CONTROL_NAMESPACE, proto::ContractVersion::new(1, 0))
                .ok();
        vec![spec]
    }

    /// Declares all 3 custom `mcp.*` signals emitted onto O-Machine's Unified Signal Bus.
    #[must_use]
    pub fn signal_specs() -> Vec<SignalSpec> {
        let contract =
            proto::SignalContract::new(MCP_CONTROL_NAMESPACE, proto::ContractVersion::new(1, 0))
                .ok();
        let attach = |mut spec: SignalSpec| {
            spec.contract.clone_from(&contract);
            spec
        };
        vec![
            attach(SignalSpec::new(SIGNAL_SERVER_CHANGED).with_description(
                "Emitted when an MCP server record is created, updated, patched, toggled, or deleted",
            )),
            attach(SignalSpec::new(SIGNAL_SERVER_STATE_CHANGED).with_description(
                "Emitted when a supervised MCP server transitions operational state (ready, degraded, needs_auth, pin_mismatch, circuit_open, disabled)",
            )),
            attach(SignalSpec::new(SIGNAL_CATALOG_CHANGED).with_description(
                "Emitted when an MCP server's discovered tool/skill manifest digest or pin status changes",
            )),
        ]
    }

    /// Returns the currently active validated global runtime defaults.
    #[must_use]
    pub fn runtime_config(&self) -> McpRuntimeConfig {
        self.runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the currently applied declarative `[config]` revision (`0` when standalone).
    #[inline]
    #[must_use]
    pub fn config_revision(&self) -> u64 {
        self.config_revision.load(Ordering::SeqCst)
    }

    fn supervisor_deps(&self) -> SupervisorDeps {
        SupervisorDeps {
            host: Arc::clone(&self.host),
            mounted: Arc::clone(&self.mounted),
            mounted_skills: Arc::clone(&self.mounted_skills),
            vault: Arc::clone(&self.vault),
            env: Arc::clone(&self.env),
            workspace_dir: self.workspace_dir.clone(),
            runtime_config: Arc::clone(&self.runtime_config),
            handshake_timeout_override: self.handshake_timeout_override,
        }
    }

    /// Loads persisted MCP server records from relative `server:*` (`ext:mcp:server:*` on server)
    /// via host `state.scan` and spawns supervisors asynchronously without blocking extension startup.
    pub async fn recover(&self) -> Result<usize> {
        let _guard = self.op_lock.lock().await;
        let entries = self.host.state_scan(MCP_STATE_PREFIX).await?;

        let mut recovered = 0_usize;
        for (key, value) in entries {
            let record: StoredServerRecord = serde_json::from_value(value).map_err(|err| {
                McpError::Transport(format!("corrupt MCP server record at '{key}': {err}"))
            })?;
            if validate_server_spec(&record.spec).is_err() {
                warn!(key = %key, "skipping invalid persisted MCP server record during recovery");
                continue;
            }
            let name = record.spec.name.clone();
            let handle = spawn_server_supervisor(record, self.supervisor_deps(), None);
            let prev = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(name.clone(), handle);
            if let Some(old) = prev {
                stop_supervisor(&name, old).await;
            }
            recovered += 1;
        }
        info!(servers = recovered, "recovered MCP server supervisors");
        Ok(recovered)
    }

    /// Gracefully stops every supervised MCP server (closing `stdio` process groups and HTTP
    /// sessions) and clears all published capability groups.
    pub async fn shutdown(&self) {
        let handles: Vec<(String, ServerHandle)> = {
            let mut map = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_iter().collect()
        };

        for (name, handle) in handles {
            stop_supervisor(&name, handle).await;
        }
        self.mounted.clear_all(self.host.as_ref()).await;
        self.mounted_skills.clear_all(self.host.as_ref()).await;
    }

    /// Aggregates fleet-wide MCP server health counts, active tool/skill totals, global config
    /// defaults, and actionable attention items (`mcp.status`).
    pub async fn status(&self) -> McpStatusReport {
        let servers = self.list_servers().await;
        let mut counts = McpStatusCounts {
            total: servers.len(),
            ..McpStatusCounts::default()
        };
        let mut total_tools = 0_usize;
        let mut total_filtered_tools = 0_usize;
        let mut total_skills = 0_usize;
        let mut attention = Vec::new();

        for s in &servers {
            if s.enabled {
                counts.enabled += 1;
            } else {
                counts.disabled += 1;
            }
            match s.state {
                McpServerState::Disabled => {}
                McpServerState::Connecting => counts.connecting += 1,
                McpServerState::Ready => counts.ready += 1,
                McpServerState::Degraded => counts.degraded += 1,
                McpServerState::NeedsAuth => counts.needs_auth += 1,
                McpServerState::PinMismatch => counts.pin_mismatch += 1,
                McpServerState::CircuitOpen => counts.circuit_open += 1,
            }
            total_tools += s.tools_count;
            total_filtered_tools += s.filtered_tools_count;
            total_skills += s.skills_count;

            if let Some(item) = build_attention_item(s) {
                attention.push(item);
            }
        }

        McpStatusReport {
            config_revision: self.config_revision(),
            defaults: self.runtime_config(),
            counts,
            total_tools,
            total_filtered_tools,
            total_skills,
            attention,
        }
    }

    /// Verifies host `StateStore` and `SecretStore` connectivity and summarizes current fleet
    /// readiness (`mcp.test_config`, bound as `[config].test_action`).
    pub async fn test_config(&self) -> McpConfigTestReport {
        let state_store_ok = self.host.state_scan(MCP_STATE_PREFIX).await.is_ok();
        let secret_store_ok = self.host.probe_secret_store().await.is_ok();
        let status = self.status().await;
        let ok = state_store_ok && secret_store_ok;
        let message = if !state_store_ok {
            "host StateStore probe failed".to_owned()
        } else if !secret_store_ok {
            "host SecretStore probe failed".to_owned()
        } else if status.attention.is_empty() {
            format!(
                "MCP adapter healthy ({}/{} server(s) ready, config rev {})",
                status.counts.ready, status.counts.total, status.config_revision
            )
        } else {
            format!(
                "MCP adapter reachable ({}/{} ready, {} server(s) need attention)",
                status.counts.ready,
                status.counts.total,
                status.attention.len()
            )
        };
        McpConfigTestReport {
            ok,
            config_revision: status.config_revision,
            state_store_ok,
            secret_store_ok,
            servers_total: status.counts.total,
            servers_ready: status.counts.ready,
            servers_attention: status.attention.len(),
            message,
        }
    }

    /// Lists live operational summaries for all configured MCP servers sorted by name.
    pub async fn list_servers(&self) -> Vec<McpServerSummary> {
        let snapshots: Vec<(String, Arc<RwLock<crate::supervisor::ServerSnapshot>>)> = {
            let map = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.iter()
                .map(|(name, handle)| (name.clone(), Arc::clone(&handle.snapshot)))
                .collect()
        };
        let mut out = Vec::with_capacity(snapshots.len());
        for (name, snap) in snapshots {
            let has_oauth = self.vault.has_oauth_tokens(&name).await;
            let summary = snap
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .to_summary(has_oauth);
            out.push(summary);
        }
        out
    }

    /// Returns full redacted inspection details for `name`.
    pub async fn get_server(&self, name: &str) -> Result<McpServerDetail> {
        let snapshot = {
            let map = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = map
                .get(name)
                .ok_or_else(|| McpError::NotFound(name.to_owned()))?;
            Arc::clone(&handle.snapshot)
        };
        let secrets = self.vault.load_secrets(name).await?;
        let has_oauth = self.vault.has_oauth_tokens(name).await;
        let detail = snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_detail(
                secrets.secret_env_keys(),
                secrets.secret_header_keys(),
                secrets.oauth_client_secret.is_some(),
                has_oauth,
            );
        Ok(detail)
    }

    /// Creates or hot-updates an MCP server definition + optional host secrets, persists the
    /// non-secret spec in `StateStore`, and reconciles the live supervisor immediately.
    pub async fn put_server(
        &self,
        spec: McpServerSpec,
        secrets: &McpSecretUpdate,
    ) -> Result<McpPutResult> {
        validate_server_spec(&spec)?;
        validate_secret_update(secrets)?;

        let _guard = self.op_lock.lock().await;
        let name = spec.name.clone();
        let key = format!("{MCP_STATE_PREFIX}{name}");

        let existing_record: Option<StoredServerRecord> = match self.host.state_get(&key).await? {
            Some(val) => Some(serde_json::from_value(val).map_err(|err| {
                McpError::Transport(format!("decode existing MCP record failed: {err}"))
            })?),
            None => None,
        };
        let created = existing_record.is_none();

        let _ = self.vault.apply_secret_update(&name, secrets).await?;
        let record = StoredServerRecord {
            spec: spec.clone(),
            pinned_manifest_sha256: existing_record.and_then(|r| r.pinned_manifest_sha256),
        };
        let encoded = serde_json::to_value(&record)
            .map_err(|err| McpError::Transport(format!("serialize MCP record failed: {err}")))?;
        self.host.state_set(&key, encoded).await?;

        let existing_tx = self
            .servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&name)
            .map(|h| h.cmd_tx.clone());

        let (ack_tx, ack_rx) = oneshot::channel();
        if let Some(tx) = existing_tx {
            let _ = tx.send(SupervisorCommand::Reconcile {
                spec: Box::new(spec),
                ack: Some(ack_tx),
            });
        } else {
            let handle = spawn_server_supervisor(record, self.supervisor_deps(), Some(ack_tx));
            self.servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(name.clone(), handle);
        }

        let summary = self.await_summary_ack(&name, ack_rx).await?;
        self.emit_server_changed(
            &name,
            if created { "created" } else { "updated" },
            summary.enabled,
            summary.state,
        );
        Ok(McpPutResult {
            server: summary,
            created,
        })
    }

    /// Partially updates an existing MCP server spec and/or host `0600` secrets while preserving
    /// every omitted field and existing manifest pin digest (`mcp.patch`).
    pub async fn patch_server(&self, req: &McpServerPatchRequest) -> Result<McpServerSummary> {
        validate_secret_update(&req.secrets)?;
        let _guard = self.op_lock.lock().await;
        let name = req.name.clone();
        let key = format!("{MCP_STATE_PREFIX}{name}");

        let existing_record: StoredServerRecord = match self.host.state_get(&key).await? {
            Some(val) => serde_json::from_value(val).map_err(|err| {
                McpError::Transport(format!("decode existing MCP record failed: {err}"))
            })?,
            None => return Err(McpError::NotFound(name)),
        };

        let merged_spec = apply_server_patch(&existing_record.spec, req)?;
        let _ = self.vault.apply_secret_update(&name, &req.secrets).await?;

        let record = StoredServerRecord {
            spec: merged_spec.clone(),
            pinned_manifest_sha256: existing_record.pinned_manifest_sha256,
        };
        let encoded = serde_json::to_value(&record)
            .map_err(|err| McpError::Transport(format!("serialize MCP record failed: {err}")))?;
        self.host.state_set(&key, encoded).await?;

        let existing_tx = self
            .servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&name)
            .map(|h| h.cmd_tx.clone());

        let (ack_tx, ack_rx) = oneshot::channel();
        if let Some(tx) = existing_tx {
            let _ = tx.send(SupervisorCommand::Reconcile {
                spec: Box::new(merged_spec),
                ack: Some(ack_tx),
            });
        } else {
            let handle = spawn_server_supervisor(record, self.supervisor_deps(), Some(ack_tx));
            self.servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(name.clone(), handle);
        }

        let summary = self.await_summary_ack(&name, ack_rx).await?;
        self.emit_server_changed(&name, "patched", summary.enabled, summary.state);
        Ok(summary)
    }

    /// Exports strictly redacted MCP server definitions in `mcp_servers_json`, `native_json`, or
    /// `toml` format (`mcp.export`). Secret values are never included.
    pub async fn export_servers(&self, req: &McpExportRequest) -> Result<McpExportResponse> {
        let all_specs: BTreeMap<String, McpServerSpec> = {
            let map = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.iter()
                .map(|(name, handle)| {
                    let spec = handle
                        .snapshot
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .spec
                        .clone();
                    (name.clone(), spec)
                })
                .collect()
        };

        let selected_specs: Vec<McpServerSpec> = if req.names.is_empty() {
            all_specs
                .into_values()
                .filter(|spec| req.include_disabled || spec.enabled)
                .collect()
        } else {
            let requested: BTreeSet<&str> = req.names.iter().map(String::as_str).collect();
            let mut out = Vec::with_capacity(requested.len());
            for name in requested {
                let spec = all_specs
                    .get(name)
                    .ok_or_else(|| McpError::NotFound(name.to_owned()))?;
                out.push(spec.clone());
            }
            out
        };

        let mut owned_keys: Vec<(McpServerSpec, Vec<String>, Vec<String>)> =
            Vec::with_capacity(selected_specs.len());
        for spec in selected_specs {
            let secrets = self.vault.load_secrets(&spec.name).await?;
            let env_keys = secrets.secret_env_keys();
            let header_keys = secrets.secret_header_keys();
            owned_keys.push((spec, env_keys, header_keys));
        }

        let entries: Vec<McpExportEntry<'_>> = owned_keys
            .iter()
            .map(|(spec, env_keys, header_keys)| McpExportEntry {
                spec,
                secret_env_keys: env_keys.as_slice(),
                secret_header_keys: header_keys.as_slice(),
            })
            .collect();
        let content = render_export_manifest(&entries, req.format)?;
        Ok(McpExportResponse {
            format: req.format,
            server_count: owned_keys.len(),
            content,
        })
    }

    /// Permanently removes an MCP server, stops its supervisor, unmounts its capabilities and
    /// remote skills, and deletes its `StateStore` record and host `SecretStore` credentials.
    pub async fn delete_server(&self, name: &str) -> Result<McpDeleteResult> {
        let _guard = self.op_lock.lock().await;
        self.oauth.clear_pending(name).await;

        let handle = self
            .servers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(name);
        let had_live = handle.is_some();
        if let Some(handle) = handle {
            stop_supervisor(name, handle).await;
        }
        let _ = self.mounted.remove(name, self.host.as_ref()).await;
        let _ = self.mounted_skills.remove(name, self.host.as_ref()).await;

        let key = format!("{MCP_STATE_PREFIX}{name}");
        let existed = self.host.state_get(&key).await?.is_some();
        self.host.state_delete(&key).await?;
        self.vault.delete_server_secrets(name).await?;
        let removed = existed || had_live;
        if removed {
            self.emit_server_changed(name, "deleted", false, McpServerState::Disabled);
        }
        Ok(McpDeleteResult {
            name: name.to_owned(),
            removed,
        })
    }

    /// Hot-enables or disables an existing MCP server without removing its config or credentials.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<McpServerSummary> {
        let _guard = self.op_lock.lock().await;
        let tx = self.command_sender(name)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::SetEnabled {
            enabled,
            ack: ack_tx,
        });
        let summary = tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx)
            .await
            .map_err(|_| {
                McpError::Transport(format!("timed out updating enabled state for '{name}'"))
            })?
            .map_err(|_| McpError::NotFound(name.to_owned()))??;
        self.emit_server_changed(
            name,
            if enabled { "enabled" } else { "disabled" },
            summary.enabled,
            summary.state,
        );
        Ok(summary)
    }

    /// Resets circuit-breaker state and immediately reconnects an enabled MCP server.
    pub async fn reconnect(&self, name: &str) -> Result<McpServerSummary> {
        let tx = self.command_sender(name)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::Reconnect { ack: ack_tx });
        self.await_summary_ack(name, ack_rx).await
    }

    /// Accepts a drifted upstream tool manifest hash and remounts the server's capabilities.
    pub async fn accept_pin(&self, name: &str) -> Result<McpServerSummary> {
        let _guard = self.op_lock.lock().await;
        let tx = self.command_sender(name)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::AcceptPin { ack: ack_tx });
        tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx)
            .await
            .map_err(|_| McpError::Transport(format!("timed out accepting pin for '{name}'")))?
            .map_err(|_| McpError::NotFound(name.to_owned()))?
    }

    /// Initiates a headless OAuth 2.1 PKCE authorization flow for a Streamable HTTP MCP server.
    pub async fn begin_auth(&self, req: &McpAuthBeginRequest) -> Result<McpAuthBeginResult> {
        let (spec, cached_challenge, invalid_grant_tx) = {
            let map = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let handle = map
                .get(&req.name)
                .ok_or_else(|| McpError::NotFound(req.name.clone()))?;
            let snap = handle
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                snap.spec.clone(),
                snap.cached_auth_challenge.clone(),
                handle.invalid_grant_tx.clone(),
            )
        };
        self.oauth
            .begin_authorization(
                &spec,
                req,
                cached_challenge.as_deref(),
                &self.vault,
                Some(invalid_grant_tx),
                self.host.now_ms(),
            )
            .await
    }

    /// Completes a headless OAuth 2.1 PKCE flow, persists tokens in host `SecretStore`, and reconnects.
    pub async fn complete_auth(
        &self,
        req: &McpAuthCompleteRequest,
    ) -> Result<McpAuthCompleteResult> {
        let tx = self.command_sender(&req.name)?;
        self.oauth
            .complete_authorization(
                &req.name,
                &req.auth_id,
                &req.callback_url,
                self.host.now_ms(),
            )
            .await?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::AuthCompleted { ack: ack_tx });
        let server = self.await_summary_ack(&req.name, ack_rx).await?;
        Ok(McpAuthCompleteResult { server })
    }

    /// Clears stored OAuth tokens for `name` and disconnects its live session.
    pub async fn revoke_auth(&self, name: &str) -> Result<McpRevokeAuthResult> {
        let _guard = self.op_lock.lock().await;
        let tx = self.command_sender(name)?;
        self.oauth.clear_pending(name).await;
        let cleared = self.vault.clear_oauth_tokens(name).await?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::AuthRevoked { ack: ack_tx });
        let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, ack_rx).await;
        Ok(McpRevokeAuthResult {
            name: name.to_owned(),
            cleared,
        })
    }

    fn command_sender(
        &self,
        name: &str,
    ) -> Result<tokio::sync::mpsc::UnboundedSender<SupervisorCommand>> {
        self.servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .map(|h| h.cmd_tx.clone())
            .ok_or_else(|| McpError::NotFound(name.to_owned()))
    }

    async fn summary_for(&self, name: &str) -> Result<McpServerSummary> {
        let snap = {
            let map = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                &map.get(name)
                    .ok_or_else(|| McpError::NotFound(name.to_owned()))?
                    .snapshot,
            )
        };
        let has_oauth = self.vault.has_oauth_tokens(name).await;
        let summary = snap
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_summary(has_oauth);
        Ok(summary)
    }

    fn emit_server_changed(
        &self,
        server: &str,
        op: &'static str,
        enabled: bool,
        state: McpServerState,
    ) {
        self.host.emit_signal(
            SIGNAL_SERVER_CHANGED,
            json!({
                "server": server,
                "op": op,
                "enabled": enabled,
                "state": state,
            }),
        );
    }

    fn apply_config_snapshot(&self, snapshot: &ExtensionConfigSnapshot) {
        let defaults = McpRuntimeConfig::default();
        match McpRuntimeConfig::from_snapshot(snapshot, &defaults) {
            Ok(next) => {
                let timeout_changed = {
                    let mut guard = self
                        .runtime_config
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let changed =
                        guard.default_request_timeout_secs != next.default_request_timeout_secs;
                    *guard = next;
                    changed
                };
                self.config_revision
                    .store(snapshot.revision, Ordering::SeqCst);
                info!(
                    revision = snapshot.revision,
                    "applied hot-reloaded MCP runtime configuration"
                );
                if timeout_changed {
                    let senders: Vec<tokio::sync::mpsc::UnboundedSender<SupervisorCommand>> = self
                        .servers
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .values()
                        .map(|h| h.cmd_tx.clone())
                        .collect();
                    for tx in senders {
                        let _ = tx.send(SupervisorCommand::ConfigUpdated);
                    }
                }
            }
            Err(err) => {
                warn!(
                    revision = snapshot.revision,
                    error = %err,
                    "ignoring invalid MCP ExtensionConfigSnapshot; retaining previous runtime config"
                );
            }
        }
    }

    async fn await_summary_ack(
        &self,
        name: &str,
        ack_rx: oneshot::Receiver<McpServerSummary>,
    ) -> Result<McpServerSummary> {
        match tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await {
            Ok(Ok(summary)) => Ok(summary),
            Ok(Err(_)) => Err(McpError::NotFound(name.to_owned())),
            Err(_) => self.summary_for(name).await,
        }
    }
}

#[derive(Deserialize)]
struct PutPayload {
    spec: McpServerSpec,
    #[serde(default)]
    secrets: McpSecretUpdate,
}

#[derive(Deserialize)]
struct NamePayload {
    name: String,
}

#[derive(Deserialize)]
struct SetEnabledPayload {
    name: String,
    enabled: bool,
}

#[async_trait]
impl ExtensionHandler for McpManager {
    async fn on_registered(&self, epoch: u64, reconnected: bool) {
        if let Err(err) = self.mounted.resync_all(self.host.as_ref()).await {
            warn!(epoch, reconnected, error = %err, "failed to re-sync MCP capability groups after registration");
        }
        if reconnected {
            let senders: Vec<tokio::sync::mpsc::UnboundedSender<SupervisorCommand>> = self
                .servers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .map(|handle| handle.cmd_tx.clone())
                .collect();
            for tx in senders {
                let _ = tx.send(SupervisorCommand::ResyncSkills);
            }
        } else if let Err(err) = self.mounted_skills.resync_all(self.host.as_ref()).await {
            warn!(epoch, reconnected, error = %err, "failed to sync MCP skills after registration");
        }
    }

    async fn on_config_changed(&self, snapshot: Arc<ExtensionConfigSnapshot>) {
        self.apply_config_snapshot(&snapshot);
    }

    async fn invoke_capability(
        &self,
        group: &str,
        name: &str,
        args: Value,
        ctx: ExtensionCallContext,
    ) -> std::result::Result<CapabilityOutput, ExtensionHandlerError> {
        let tool = self.mounted.lookup_tool(group, name).ok_or_else(|| {
            ExtensionHandlerError::not_found(format!(
                "MCP capability '{group}.{name}' is not mounted"
            ))
        })?;
        tool.invoke(args, &ctx, self.host.as_ref()).await
    }

    async fn invoke_control(
        &self,
        namespace: &str,
        action: &str,
        payload: Value,
        _ctx: ExtensionCallContext,
    ) -> std::result::Result<Value, ExtensionHandlerError> {
        if namespace != MCP_CONTROL_NAMESPACE {
            return Err(ExtensionHandlerError::not_found(format!(
                "unknown control namespace '{namespace}'"
            )));
        }
        match action {
            CONTROL_STATUS => to_json_value(self.status().await),
            CONTROL_TEST_CONFIG => to_json_value(self.test_config().await),
            CONTROL_LIST => Ok(json!({ "servers": self.list_servers().await })),
            CONTROL_GET => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.get_server(&req.name).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            CONTROL_PUT => {
                let req: PutPayload = decode_payload(action, payload)?;
                let res = self
                    .put_server(req.spec, &req.secrets)
                    .await
                    .map_err(map_mcp_error)?;
                to_json_value(res)
            }
            CONTROL_PATCH => {
                let req: McpServerPatchRequest = decode_payload(action, payload)?;
                let server = self.patch_server(&req).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            CONTROL_EXPORT => {
                let req: McpExportRequest = if payload.is_null() {
                    McpExportRequest::default()
                } else {
                    decode_payload(action, payload)?
                };
                let res = self.export_servers(&req).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            CONTROL_DELETE => {
                let req: NamePayload = decode_payload(action, payload)?;
                let res = self.delete_server(&req.name).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            CONTROL_SET_ENABLED => {
                let req: SetEnabledPayload = decode_payload(action, payload)?;
                let server = self
                    .set_enabled(&req.name, req.enabled)
                    .await
                    .map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            CONTROL_RECONNECT => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.reconnect(&req.name).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            CONTROL_PIN_ACCEPT => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.accept_pin(&req.name).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            CONTROL_AUTH_BEGIN => {
                let req: McpAuthBeginRequest = decode_payload(action, payload)?;
                let res = self.begin_auth(&req).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            CONTROL_AUTH_COMPLETE => {
                let req: McpAuthCompleteRequest = decode_payload(action, payload)?;
                let res = self.complete_auth(&req).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            CONTROL_AUTH_REVOKE => {
                let req: NamePayload = decode_payload(action, payload)?;
                let res = self.revoke_auth(&req.name).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            other => Err(ExtensionHandlerError::not_found(format!(
                "unknown mcp control action '{other}'"
            ))),
        }
    }
}

async fn stop_supervisor(name: &str, mut handle: ServerHandle) {
    handle.shutdown.cancel();
    let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
    if tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, &mut handle.task)
        .await
        .is_err()
    {
        warn!(
            server = %name,
            timeout_secs = SHUTDOWN_JOIN_TIMEOUT.as_secs(),
            "MCP server supervisor did not exit before shutdown timeout; aborting task"
        );
        handle.task.abort();
        let _ = handle.task.await;
    }
}

fn build_attention_item(summary: &McpServerSummary) -> Option<McpAttentionItem> {
    let (reason, suggested_action) = match summary.state {
        McpServerState::NeedsAuth => (
            summary
                .last_error
                .clone()
                .unwrap_or_else(|| "OAuth 2.1 authorization required".to_owned()),
            format!("om mcp auth {}", summary.name),
        ),
        McpServerState::PinMismatch => (
            summary.last_error.clone().unwrap_or_else(|| {
                "Tool/skill manifest drifted under strict pin policy".to_owned()
            }),
            format!("om mcp pin-accept {}", summary.name),
        ),
        McpServerState::CircuitOpen => (
            summary.last_error.clone().unwrap_or_else(|| {
                format!(
                    "Circuit breaker open after {} consecutive failure(s)",
                    summary.consecutive_failures
                )
            }),
            format!("om mcp reconnect {}", summary.name),
        ),
        McpServerState::Degraded => (
            summary.last_error.clone().unwrap_or_else(|| {
                format!(
                    "Transiently degraded ({} consecutive failure(s)); reconnecting",
                    summary.consecutive_failures
                )
            }),
            format!("om mcp inspect {}", summary.name),
        ),
        McpServerState::Ready if summary.pin_status == McpPinStatus::DriftWarned => (
            summary
                .last_error
                .clone()
                .unwrap_or_else(|| "Manifest drift detected (policy=warn)".to_owned()),
            format!("om mcp pin-accept {}", summary.name),
        ),
        McpServerState::Disabled | McpServerState::Connecting | McpServerState::Ready => {
            return None;
        }
    };
    Some(McpAttentionItem {
        server: summary.name.clone(),
        state: summary.state,
        pin_status: summary.pin_status,
        reason,
        suggested_action,
    })
}

fn name_only_schema() -> Value {
    json!({
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": { "type": "string", "description": "MCP server identifier" }
        },
        "additionalProperties": false
    })
}

fn build_control_actions() -> Vec<ControlActionSpec> {
    let mut actions = vec![
        ControlActionSpec::new(
            CONTROL_STATUS,
            "Return fleet-wide MCP server counts, global defaults, and actionable alerts",
        ),
        ControlActionSpec::new(
            CONTROL_TEST_CONFIG,
            "Probe StateStore/SecretStore reachability and summarize MCP fleet readiness",
        ),
        ControlActionSpec::new(
            CONTROL_LIST,
            "List configured MCP servers and live operational summaries",
        ),
        ControlActionSpec::new(
            CONTROL_GET,
            "Fetch full redacted spec, tools (with input schemas), skills, stderr tail, and upstream logs for one MCP server",
        )
        .with_input_schema(name_only_schema()),
        ControlActionSpec::new(
            CONTROL_PUT,
            "Create or replace an MCP server configuration and optional host 0600 secrets",
        )
        .with_input_schema(put_action_schema()),
        ControlActionSpec::new(
            CONTROL_PATCH,
            "Partially update an existing MCP server spec and/or secrets while preserving omitted fields",
        )
        .with_input_schema(patch_action_schema()),
        ControlActionSpec::new(
            CONTROL_EXPORT,
            "Export strictly redacted MCP server definitions (mcp_servers_json, native_json, or toml)",
        )
        .with_input_schema(export_action_schema()),
        ControlActionSpec::new(
            CONTROL_DELETE,
            "Stop, unmount capabilities and skills, and delete an MCP server and its secrets",
        )
        .with_input_schema(name_only_schema()),
    ];
    actions.extend(build_lifecycle_and_auth_actions());
    actions
}

fn build_lifecycle_and_auth_actions() -> Vec<ControlActionSpec> {
    vec![
        ControlActionSpec::new(
            CONTROL_SET_ENABLED,
            "Hot-enable or disable an MCP server without deleting config or OAuth tokens",
        )
        .with_input_schema(json!({
            "type": "object",
            "required": ["name", "enabled"],
            "properties": {
                "name": { "type": "string" },
                "enabled": { "type": "boolean" }
            },
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_RECONNECT,
            "Reset circuit-breaker backoff and force an immediate MCP reconnect",
        )
        .with_input_schema(name_only_schema()),
        ControlActionSpec::new(
            CONTROL_PIN_ACCEPT,
            "Accept a drifted upstream tool/skill manifest SHA-256 digest",
        )
        .with_input_schema(name_only_schema()),
        ControlActionSpec::new(
            CONTROL_AUTH_BEGIN,
            "Start headless OAuth 2.1 PKCE authorization for a Streamable HTTP MCP server",
        )
        .with_input_schema(json!({
            "type": "object",
            "required": ["name", "redirect_uri"],
            "properties": {
                "name": { "type": "string" },
                "redirect_uri": { "type": "string" },
                "scopes": { "type": "array", "items": { "type": "string" } }
            },
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_AUTH_COMPLETE,
            "Complete OAuth 2.1 PKCE callback code exchange and reconnect the server",
        )
        .with_input_schema(json!({
            "type": "object",
            "required": ["name", "auth_id", "callback_url"],
            "properties": {
                "name": { "type": "string" },
                "auth_id": { "type": "string" },
                "callback_url": { "type": "string" }
            },
            "additionalProperties": false
        })),
        ControlActionSpec::new(
            CONTROL_AUTH_REVOKE,
            "Revoke stored host 0600 OAuth tokens and disconnect the server",
        )
        .with_input_schema(name_only_schema()),
    ]
}

fn put_action_schema() -> Value {
    json!({
        "type": "object",
        "required": ["spec"],
        "properties": {
            "spec": { "type": "object", "description": "Full non-secret McpServerSpec" },
            "secrets": {
                "type": "object",
                "description": "Write-only host 0600 secret env/headers/OAuth client_secret upserts and unsets"
            }
        },
        "additionalProperties": false
    })
}

fn patch_action_schema() -> Value {
    json!({
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": { "type": "string" },
            "enabled": { "type": "boolean" },
            "transport": { "type": "object" },
            "exposure": { "type": "string", "enum": ["bot", "foreground", "both"] },
            "claim": { "type": ["string", "null"] },
            "instructions": { "type": ["string", "null"] },
            "allow_tools": { "type": "array", "items": { "type": "string" } },
            "deny_tools": { "type": "array", "items": { "type": "string" } },
            "mount_skills": { "type": "boolean" },
            "allow_skills": { "type": "array", "items": { "type": "string" } },
            "deny_skills": { "type": "array", "items": { "type": "string" } },
            "pin_policy": { "type": "string", "enum": ["warn", "strict", "off"] },
            "request_timeout_secs": { "type": ["integer", "null"], "minimum": 1, "maximum": 86400 },
            "tool_effects": { "type": "object", "description": "Per-tool CapabilityEffect override upserts keyed by raw MCP tool name" },
            "unset_tool_effects": { "type": "array", "items": { "type": "string" } },
            "clear_tool_effects": { "type": "boolean" },
            "secrets": { "type": "object" }
        },
        "additionalProperties": false
    })
}

fn export_action_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "format": { "type": "string", "enum": ["mcp_servers_json", "native_json", "toml"] },
            "names": { "type": "array", "items": { "type": "string" } },
            "include_disabled": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn decode_payload<T: serde::de::DeserializeOwned>(
    action: &str,
    payload: Value,
) -> std::result::Result<T, ExtensionHandlerError> {
    serde_json::from_value(payload).map_err(|err| {
        ExtensionHandlerError::invalid_argument(format!("invalid 'mcp.{action}' payload: {err}"))
    })
}

fn to_json_value<T: serde::Serialize>(val: T) -> std::result::Result<Value, ExtensionHandlerError> {
    serde_json::to_value(val).map_err(|err| {
        ExtensionHandlerError::internal(format!("serialize MCP response failed: {err}"))
    })
}

fn map_mcp_error(err: McpError) -> ExtensionHandlerError {
    match err {
        McpError::InvalidArgument(msg) | McpError::PinMismatch(msg) => {
            ExtensionHandlerError::invalid_argument(msg)
        }
        McpError::NotFound(name) => {
            ExtensionHandlerError::not_found(format!("MCP server '{name}' not found"))
        }
        McpError::AuthRequired(msg) | McpError::OAuth(msg) => {
            ExtensionHandlerError::unauthorized(msg)
        }
        McpError::Vault(msg) | McpError::Transport(msg) => ExtensionHandlerError::internal(msg),
    }
}
