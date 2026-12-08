// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Top-level [`McpManager`] orchestrating dynamic MCP server persistence (`StateStore` Syscalls),
//! host `0600` credential storage ([`McpSecretVault`]), per-server supervisors, headless OAuth 2.1,
//! and Extension Plane Upcall #1 (`Capability`) + Upcall #4 (`Control` `"mcp.*"`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use proto::{CapabilityOutput, Value};
use sdk::{ExtensionCallContext, ExtensionHandler, ExtensionHandlerError};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tracing::{info, warn};

use crate::contract::{
    MCP_CONTROL_NAMESPACE, MCP_STATE_PREFIX, McpAuthBeginRequest, McpAuthBeginResult,
    McpAuthCompleteRequest, McpAuthCompleteResult, McpDeleteResult, McpError, McpPutResult,
    McpRevokeAuthResult, McpSecretUpdate, McpServerDetail, McpServerSpec, McpServerSummary, Result,
    validate_secret_update, validate_server_spec,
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
            oauth: Arc::new(PendingAuthRegistry::new()),
            op_lock: Mutex::new(()),
            servers: RwLock::new(BTreeMap::new()),
        }
    }

    fn supervisor_deps(&self) -> SupervisorDeps {
        SupervisorDeps {
            host: Arc::clone(&self.host),
            mounted: Arc::clone(&self.mounted),
            mounted_skills: Arc::clone(&self.mounted_skills),
            vault: Arc::clone(&self.vault),
            env: Arc::clone(&self.env),
            workspace_dir: self.workspace_dir.clone(),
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
    /// sessions) and clears all published capability groups.
    pub async fn shutdown(&self) {
        let handles: Vec<(String, ServerHandle)> = {
            let mut map = self
                .servers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *map).into_iter().collect()
        };

        for (_, handle) in handles {
            let _ = handle.cmd_tx.send(SupervisorCommand::Shutdown);
            let _ = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, handle.task).await;
        }
        self.mounted.clear_all(self.host.as_ref()).await;
        self.mounted_skills.clear_all(self.host.as_ref()).await;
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
        Ok(McpPutResult {
            server: summary,
            created,
        })
    }

    /// Permanently removes an MCP server, stops its supervisor, unmounts its capabilities,
    /// and deletes its `StateStore` record and host `SecretStore` credentials.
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
        let _ = self.mounted.remove(name, self.host.as_ref()).await;

        let key = format!("{MCP_STATE_PREFIX}{name}");
        let existed = self.host.state_get(&key).await?.is_some();
        self.host.state_delete(&key).await?;
        self.vault.delete_server_secrets(name).await?;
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
        self.await_summary_ack(name, ack_rx).await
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
        let groups = self.mounted.all_capability_groups();
        if !groups.is_empty()
            && let Err(err) = self.host.sync_capability_groups(groups).await
        {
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
        } else {
            let skills = self.mounted_skills.all_skills();
            if !skills.is_empty()
                && let Err(err) = self.host.sync_skills(skills).await
            {
                warn!(epoch, reconnected, error = %err, "failed to sync MCP skills after registration");
            }
        }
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
            "list" => Ok(json!({ "servers": self.list_servers().await })),
            "get" => {
                let req: NamePayload = decode_payload(action, payload)?;
                let server = self.get_server(&req.name).await.map_err(map_mcp_error)?;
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
            other => Err(ExtensionHandlerError::invalid_argument(format!(
                "unknown mcp control action '{other}'"
            ))),
        }
    }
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
