// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-boundary gateway client ([`GatewayMcpHostPort`]) decoupling `McpManager` completely from
//! `kernel` internals, plus the minimal 3-method [`SecretVaultStore`] trait for `McpSecretVault`:
//! - [`GatewayMcpHostPort`] talks exclusively to `oms` over Control Plane Syscalls
//!   (`state.*`, `secret.*`, `POST /v1/blobs`) and Extension Plane (`CapabilitiesSync`, `SkillsSync`).

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use proto::capability::CapabilityGroup;
use proto::event::BlobData;
use proto::skill::RemoteSkillSpec;
use proto::{BlobId, SourceId, Value};
use sdk::{ExtensionSender, GatewayError, OMachineClient};
use zeroize::Zeroize as _;

use crate::contract::{McpError, Result};

/// Minimal async `SecretStore` boundary required by [`crate::McpSecretVault`].
#[async_trait]
pub trait SecretVaultStore: Send + Sync + 'static {
    /// Reads one host `SecretStore` value from the extension's isolated namespace (`"mcp"`).
    async fn secret_get(&self, key: &str) -> Result<Option<String>>;

    /// Writes one host `SecretStore` value into the extension's isolated namespace (`"mcp"`).
    async fn secret_set(&self, key: &str, value: String) -> Result<()>;

    /// Deletes one host `SecretStore` key from the extension's isolated namespace (`"mcp"`).
    async fn secret_delete(&self, key: &str) -> Result<bool>;
}

/// Production host-boundary client backed by [`OMachineClient`] (Syscalls + `/v1/blobs`) and
/// [`ExtensionSender`] (`CapabilitiesSync`, `SkillsSync`).
#[derive(Clone)]
pub struct GatewayMcpHostPort {
    source_id: SourceId,
    omachine: OMachineClient,
    sender: ExtensionSender,
}

impl std::fmt::Debug for GatewayMcpHostPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayMcpHostPort")
            .field("source_id", &self.source_id)
            .finish_non_exhaustive()
    }
}

impl GatewayMcpHostPort {
    /// Creates a [`GatewayMcpHostPort`] bound to `source_id`, `omachine`, and `sender`.
    #[must_use]
    pub const fn new(
        source_id: SourceId,
        omachine: OMachineClient,
        sender: ExtensionSender,
    ) -> Self {
        Self {
            source_id,
            omachine,
            sender,
        }
    }

    /// Returns the authoritative [`SourceId`] assigned to this MCP extension (e.g. `"ext:mcp"`).
    #[must_use]
    pub const fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the current wall-clock Unix timestamp in milliseconds.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        system_now_ms()
    }

    /// Reads one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    pub async fn state_get(&self, key: &str) -> Result<Option<Value>> {
        self.omachine
            .state()
            .get(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.get '{key}' failed: {err}")))
    }

    /// Writes one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    pub async fn state_set(&self, key: &str, value: Value) -> Result<()> {
        self.omachine
            .state()
            .set(key, value)
            .await
            .map_err(|err| McpError::Transport(format!("state.set '{key}' failed: {err}")))
    }

    /// Deletes one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    pub async fn state_delete(&self, key: &str) -> Result<()> {
        self.omachine
            .state()
            .delete(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.delete '{key}' failed: {err}")))
    }

    /// Scans all `StateStore` entries matching relative `prefix` (paginated to completion via keyset cursors).
    pub async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        let entries = self
            .omachine
            .state()
            .scan_all(prefix)
            .await
            .map_err(|err| McpError::Transport(format!("state.scan '{prefix}' failed: {err}")))?;
        Ok(entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect())
    }

    /// Checks whether a content-addressed blob already exists in the host `BlobStore` (`HEAD /v1/blobs/{id}`).
    pub async fn head_blob(&self, id: &BlobId) -> Result<bool> {
        match self.omachine.blobs().head(id).await {
            Ok(_) => Ok(true),
            Err(GatewayError::NotFound(_)) => Ok(false),
            Err(err) => Err(McpError::Transport(format!(
                "blob head '{id}' failed: {err}"
            ))),
        }
    }

    /// Uploads a raw binary attachment to the host `BlobStore` and returns its [`BlobId`].
    pub async fn upload_blob(&self, blob: BlobData) -> Result<BlobId> {
        let receipt = self
            .omachine
            .blobs()
            .upload(blob)
            .await
            .map_err(|err| McpError::Transport(format!("blob upload failed: {err}")))?;
        Ok(receipt.id)
    }

    /// Atomically publishes the full list of currently active MCP [`CapabilityGroup`]s over
    /// `WS /v1/extension` (`CapabilitiesSync`).
    pub async fn sync_capability_groups(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.sender
            .sync_capabilities(groups)
            .await
            .map_err(|err| McpError::Transport(format!("capabilities_sync failed: {err}")))
    }

    /// Atomically publishes the full list of currently active MCP [`RemoteSkillSpec`] trees over
    /// `WS /v1/extension` (`SkillsSync`).
    pub async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        self.sender
            .sync_skills(skills)
            .await
            .map_err(|err| McpError::Transport(format!("skills_sync failed: {err}")))
    }

    /// Probes read-only access to the host `SecretStore` namespace (`"secret.list_keys"`).
    pub async fn probe_secret_store(&self) -> Result<()> {
        let _ = self
            .omachine
            .secrets()
            .list_keys(None)
            .await
            .map_err(|err| McpError::Vault(format!("secret.list_keys failed: {err}")))?;
        Ok(())
    }

    /// Emits a best-effort custom signal on the Unified Signal Bus (`signal.emit`).
    ///
    /// Runs asynchronously so signal delivery never blocks supervisor progress or RPC responses,
    /// and tolerates missing `signal_emit` permissions on standalone/legacy tokens.
    pub fn emit_signal(&self, name: &'static str, payload: Value) {
        let client = self.omachine.clone();
        tokio::spawn(async move {
            if let Err(err) = client.signals().emit_simple(name, payload).await {
                tracing::debug!(
                    signal = name,
                    error = %err,
                    "best-effort MCP signal emission skipped"
                );
            }
        });
    }
}

#[async_trait]
impl SecretVaultStore for GatewayMcpHostPort {
    async fn secret_get(&self, key: &str) -> Result<Option<String>> {
        self.omachine
            .secrets()
            .get(None, key)
            .await
            .map_err(|err| McpError::Vault(format!("secret.get '{key}' failed: {err}")))
    }

    async fn secret_set(&self, key: &str, mut value: String) -> Result<()> {
        let res = self
            .omachine
            .secrets()
            .set(None, key, &value)
            .await
            .map_err(|err| McpError::Vault(format!("secret.set '{key}' failed: {err}")));
        value.zeroize();
        res
    }

    async fn secret_delete(&self, key: &str) -> Result<bool> {
        self.omachine
            .secrets()
            .delete(None, key)
            .await
            .map_err(|err| McpError::Vault(format!("secret.delete '{key}' failed: {err}")))
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
