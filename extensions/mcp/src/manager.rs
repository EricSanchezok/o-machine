// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`McpManager`] orchestrating dynamic MCP server persistence (`StateStore`),
//! `0600` credential storage ([`McpSecretVault`]), per-server supervisors, headless OAuth 2.1,
//! and O-Machine's `ControlNamespace` (`mcp.*`) RPC surface.
//!
//! Strictly preserves runtime `Arc` acyclicity: holds only lower-layer dependencies
//! (`CapabilityRegistry`, `StateStore`, `Clock`), never `Arc<Gateway>` or `Arc<Kernel>`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use kernel::Clock;
use kernel::capability::CapabilityRegistry;
use kernel::gateway::ControlNamespace;
use kernel::store::StateStore;
use kernel::{KernelError, Result as KernelResult, StoreErrorKind};
use proto::Value;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tracing::info;

use crate::contract::{
    MCP_STATE_PREFIX, McpAuthBeginRequest, McpAuthBeginResult, McpAuthCompleteRequest,
    McpAuthCompleteResult, McpDeleteResult, McpError, McpPutResult, McpRevokeAuthResult,
    McpSecretUpdate, McpServerDetail, McpServerSpec, McpServerSummary, Result,
    validate_secret_update, validate_server_spec,
};
use crate::oauth::PendingAuthRegistry;
use crate::supervisor::{
    ServerHandle, StoredServerRecord, SupervisorCommand, SupervisorDeps, spawn_server_supervisor,
};
use crate::vault::{McpEnvSnapshot, McpSecretVault};

const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(25);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(6);

/// Host wiring configuration for [`McpManager`].
#[derive(Debug, Clone)]
pub struct McpManagerConfig {
    /// Partitioned `0700` host directory (`<data-dir>/mcp`) storing `0600` secrets & OAuth tokens.
    pub mcp_dir: PathBuf,
    /// Sandboxed server `workspace/` directory used as the default `cwd` for `stdio` MCP servers.
    pub workspace_dir: PathBuf,
    /// Injectable environment snapshot (`safe baseline` + `secrets.env > Process Env` placeholders).
    pub env: McpEnvSnapshot,
}

/// Runtime manager owning all supervised MCP server connections and serving `mcp.*` Control RPCs.
pub struct McpManager {
    registry: Arc<CapabilityRegistry>,
    state: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    vault: Arc<McpSecretVault>,
    env: Arc<McpEnvSnapshot>,
    workspace_dir: PathBuf,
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
            .field("workspace_dir", &self.workspace_dir)
            .field("server_count", &count)
            .finish_non_exhaustive()
    }
}

impl McpManager {
    /// Creates a new [`McpManager`] backed by `registry`, `state`, `clock`, and `config`.
    pub fn new(
        registry: Arc<CapabilityRegistry>,
        state: Arc<dyn StateStore>,
        clock: Arc<dyn Clock>,
        config: McpManagerConfig,
    ) -> Result<Self> {
        let vault = Arc::new(McpSecretVault::new(&config.mcp_dir)?);
        Ok(Self {
            registry,
            state,
            clock,
            vault,
            env: Arc::new(config.env),
            workspace_dir: config.workspace_dir,
            oauth: Arc::new(PendingAuthRegistry::new()),
            op_lock: Mutex::new(()),
            servers: RwLock::new(BTreeMap::new()),
        })
    }

    fn supervisor_deps(&self) -> SupervisorDeps {
        SupervisorDeps {
            registry: Arc::clone(&self.registry),
            state: Arc::clone(&self.state),
            vault: Arc::clone(&self.vault),
            env: Arc::clone(&self.env),
            workspace_dir: self.workspace_dir.clone(),
        }
    }

    /// Loads persisted MCP server records from `StateStore` and spawns supervisors asynchronously
    /// without blocking daemon startup on unreachable upstream servers.
    pub async fn recover(&self) -> Result<usize> {
        let _guard = self.op_lock.lock().await;
        let entries = self
            .state
            .scan_all(MCP_STATE_PREFIX)
            .await
            .map_err(|err| McpError::Transport(format!("failed to scan MCP servers: {err}")))?;

        let mut recovered = 0_usize;
        for (key, value) in entries {
            let record: StoredServerRecord = serde_json::from_value(value).map_err(|err| {
                McpError::Transport(format!("corrupt MCP server record at '{key}': {err}"))
            })?;
            if validate_server_spec(&record.spec).is_err() {
                tracing::warn!(key = %key, "skipping invalid persisted MCP server record during recovery");
                continue;
            }
            let name = record.spec.name.clone();
            let handle = spawn_server_supervisor(record, self.supervisor_deps(), None);
            let prev = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(name, handle);
            if let Some(old) = prev {
                let _ = old.cmd_tx.send(SupervisorCommand::Shutdown);
                let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, old.task).await;
            }
            recovered += 1;
        }
        info!(servers = recovered, "recovered MCP server supervisors");
        Ok(recovered)
    }

    /// Gracefully stops every supervised MCP server (closing `stdio` process groups and HTTP
    /// sessions) and unregisters all MCP capability groups.
    pub async fn shutdown(&self) {
        let handles: Vec<(String, ServerHandle)> = {
            let mut map = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_iter().collect()
        };

        for (name, handle) in handles {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
            let _ = self.registry.unregister_group(&name);
        }
    }

    /// Non-blocking emergency teardown for synchronous `Drop` paths: signals shutdown, aborts
    /// supervisor tasks, and unregisters all MCP capability groups immediately.
    pub fn abort_all(&self) {
        let handles: Vec<(String, ServerHandle)> = {
            let mut map = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_iter().collect()
        };
        for (name, handle) in handles {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            handle.task.abort();
            let _ = self.registry.unregister_group(&name);
        }
    }

    /// Lists live operational summaries for all configured MCP servers sorted by name.
    #[must_use]
    pub fn list_servers(&self) -> Vec<McpServerSummary> {
        let map = self
            .servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.iter()
            .map(|(name, handle)| {
                let has_oauth = self.vault.has_oauth_tokens(name);
                handle
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_summary(has_oauth)
            })
            .collect()
    }

    /// Returns full redacted inspection details for `name`.
    pub fn get_server(&self, name: &str) -> Result<McpServerDetail> {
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
        let secrets = self.vault.load_secrets(name)?;
        let has_oauth = self.vault.has_oauth_tokens(name);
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

    /// Creates or hot-updates an MCP server definition + optional `0600` secrets, persists the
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

        let existing_record = self
            .state
            .get_typed::<StoredServerRecord>(&key)
            .await
            .map_err(|err| McpError::Transport(format!("failed to read MCP state: {err}")))?;
        let created = existing_record.is_none();

        let _ = self.vault.apply_secret_update(&name, secrets)?;
        let record = StoredServerRecord {
            spec: spec.clone(),
            pinned_manifest_sha256: existing_record.and_then(|r| r.pinned_manifest_sha256),
        };
        self.state
            .set_typed(&key, &record)
            .await
            .map_err(|err| McpError::Transport(format!("failed to persist MCP state: {err}")))?;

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

        let summary = await_summary_ack(&name, ack_rx, || self.summary_for(&name)).await?;
        Ok(McpPutResult {
            server: summary,
            created,
        })
    }

    /// Permanently removes an MCP server, stops its supervisor, unregisters its capabilities,
    /// and deletes its `StateStore` record and `0600` credential files.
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
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
        }
        let _ = self.registry.unregister_group(name);

        let key = format!("{MCP_STATE_PREFIX}{name}");
        let existed = self
            .state
            .get(&key)
            .await
            .map_err(|err| McpError::Transport(format!("failed to read MCP state: {err}")))?
            .is_some();
        self.state
            .delete(&key)
            .await
            .map_err(|err| McpError::Transport(format!("failed to delete MCP state: {err}")))?;
        self.vault.delete_server_files(name)?;
        Ok(McpDeleteResult {
            name: name.to_owned(),
            removed: existed || had_live,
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
        await_summary_ack(name, ack_rx, || self.summary_for(name)).await
    }

    /// Resets circuit-breaker state and immediately reconnects an enabled MCP server.
    pub async fn reconnect(&self, name: &str) -> Result<McpServerSummary> {
        let tx = self.command_sender(name)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::Reconnect { ack: ack_tx });
        await_summary_ack(name, ack_rx, || self.summary_for(name)).await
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
                self.clock.now_ms(),
            )
            .await
    }

    /// Completes a headless OAuth 2.1 PKCE flow, persists `0600` tokens, and immediately reconnects.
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
                self.clock.now_ms(),
            )
            .await?;
        let (ack_tx, ack_rx) = oneshot::channel();
        let _ = tx.send(SupervisorCommand::AuthCompleted { ack: ack_tx });
        let server = await_summary_ack(&req.name, ack_rx, || self.summary_for(&req.name)).await?;
        Ok(McpAuthCompleteResult { server })
    }

    /// Clears stored `0600` OAuth tokens for `name` and disconnects its live session.
    pub async fn revoke_auth(&self, name: &str) -> Result<McpRevokeAuthResult> {
        let _guard = self.op_lock.lock().await;
        let tx = self.command_sender(name)?;
        self.oauth.clear_pending(name).await;
        let cleared = self.vault.clear_oauth_tokens(name)?;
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

    fn summary_for(&self, name: &str) -> Result<McpServerSummary> {
        let has_oauth = self.vault.has_oauth_tokens(name);
        self.servers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .map(|h| {
                h.snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_summary(has_oauth)
            })
            .ok_or_else(|| McpError::NotFound(name.to_owned()))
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
impl ControlNamespace for McpManager {
    async fn handle(&self, action: &str, payload: Value) -> KernelResult<Value> {
        match action {
            "list" => Ok(json!({ "servers": self.list_servers() })),
            "get" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.get_server(&req.name).map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            "put" => {
                let req: PutPayload = decode_payload(action, payload)?;
                let res = self
                    .put_server(req.spec, &req.secrets)
                    .await
                    .map_err(map_mcp_error)?;
                to_json_value(res)
            }
            "delete" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let res = self.delete_server(&req.name).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            "set_enabled" => {
                let req: SetEnabledPayload = decode_payload(action, payload)?;
                let server = self
                    .set_enabled(&req.name, req.enabled)
                    .await
                    .map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            "reconnect" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.reconnect(&req.name).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            "pin_accept" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.accept_pin(&req.name).await.map_err(map_mcp_error)?;
                Ok(json!({ "server": server }))
            }
            "auth.begin" => {
                let req: McpAuthBeginRequest = decode_payload(action, payload)?;
                let res = self.begin_auth(&req).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            "auth.complete" => {
                let req: McpAuthCompleteRequest = decode_payload(action, payload)?;
                let res = self.complete_auth(&req).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            "auth.revoke" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let res = self.revoke_auth(&req.name).await.map_err(map_mcp_error)?;
                to_json_value(res)
            }
            other => Err(KernelError::InvalidArgument(format!(
                "unknown mcp control action '{other}'"
            ))),
        }
    }
}

async fn await_summary_ack(
    name: &str,
    ack_rx: oneshot::Receiver<McpServerSummary>,
    fallback: impl FnOnce() -> Result<McpServerSummary>,
) -> Result<McpServerSummary> {
    match tokio::time::timeout(COMMAND_ACK_TIMEOUT, ack_rx).await {
        Ok(Ok(summary)) => Ok(summary),
        Ok(Err(_)) => Err(McpError::NotFound(name.to_owned())),
        Err(_) => fallback(),
    }
}

fn decode_payload<T: serde::de::DeserializeOwned>(action: &str, payload: Value) -> KernelResult<T> {
    serde_json::from_value(payload).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid 'mcp.{action}' payload: {err}"))
    })
}

fn to_json_value<T: serde::Serialize>(val: T) -> KernelResult<Value> {
    serde_json::to_value(val).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize MCP response failed: {err}"),
        )
    })
}

fn map_mcp_error(err: McpError) -> KernelError {
    match err {
        McpError::InvalidArgument(msg) | McpError::PinMismatch(msg) => {
            KernelError::InvalidArgument(msg)
        }
        McpError::NotFound(name) => KernelError::CapabilityNotFound { name },
        McpError::AuthRequired(msg) | McpError::OAuth(msg) => KernelError::Unauthorized(msg),
        McpError::Vault(msg) => KernelError::store(StoreErrorKind::Internal, msg),
        McpError::Transport(msg) => KernelError::CapabilityFailed(msg),
    }
}
