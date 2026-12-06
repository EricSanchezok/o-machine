// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin async host-boundary port ([`McpHostPort`]) decoupling `McpManager` completely from
//! `kernel` internals:
//! - Production [`GatewayMcpHostPort`] talks exclusively to `oms` over Control Plane Syscalls
//!   (`state.*`, `secret.*`, `POST /v1/blobs`) and Extension Plane (`CapabilitiesSync`).

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use proto::capability::CapabilityGroup;
use proto::event::BlobData;
use proto::skill::RemoteSkillSpec;
use proto::{BlobId, SourceId, Value};
use sdk::{ExtensionSender, GatewayError, OMachineClient};
use zeroize::Zeroize as _;

use crate::contract::{McpError, Result};

/// Minimal async Syscall & Upcall boundary required by [`crate::McpManager`].
#[async_trait]
pub trait McpHostPort: Send + Sync + 'static {
    /// Returns the authoritative [`SourceId`] assigned to this MCP extension (e.g. `"ext:mcp"`).
    fn source_id(&self) -> &SourceId;

    /// Returns the current wall-clock Unix timestamp in milliseconds.
    fn now_ms(&self) -> i64;

    /// Reads one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    async fn state_get(&self, key: &str) -> Result<Option<Value>>;

    /// Writes one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    async fn state_set(&self, key: &str, value: Value) -> Result<()>;

    /// Deletes one relative `StateStore` key (transparently scoped by the server to `ext:mcp:*`).
    async fn state_delete(&self, key: &str) -> Result<()>;

    /// Scans all `StateStore` entries matching relative `prefix` (paginated to completion via keyset cursors).
    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>>;

    /// Reads one host `SecretStore` value from the extension's isolated namespace (`"mcp"`).
    async fn secret_get(&self, key: &str) -> Result<Option<String>>;

    /// Writes one host `SecretStore` value into the extension's isolated namespace (`"mcp"`).
    async fn secret_set(&self, key: &str, value: String) -> Result<()>;

    /// Deletes one host `SecretStore` key from the extension's isolated namespace (`"mcp"`).
    async fn secret_delete(&self, key: &str) -> Result<bool>;

    /// Checks whether a content-addressed blob already exists in the host `BlobStore` (`HEAD /v1/blobs/{id}`).
    async fn head_blob(&self, id: &BlobId) -> Result<bool>;

    /// Uploads a raw binary attachment to the host `BlobStore` and returns its [`BlobId`].
    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId>;

    /// Atomically publishes the full list of currently active MCP [`CapabilityGroup`]s over
    /// `WS /v1/extension` (`CapabilitiesSync`).
    async fn sync_capability_groups(&self, groups: Vec<CapabilityGroup>) -> Result<()>;

    /// Atomically publishes the full list of currently active MCP [`RemoteSkillSpec`] trees over
    /// `WS /v1/extension` (`SkillsSync`).
    async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()>;
}

/// Production [`McpHostPort`] backed by [`OMachineClient`] (Syscalls + `/v1/blobs`) and
/// [`ExtensionSender`] (`CapabilitiesSync`).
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
}

#[async_trait]
impl McpHostPort for GatewayMcpHostPort {
    fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    fn now_ms(&self) -> i64 {
        system_now_ms()
    }

    async fn state_get(&self, key: &str) -> Result<Option<Value>> {
        self.omachine
            .state()
            .get(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.get '{key}' failed: {err}")))
    }

    async fn state_set(&self, key: &str, value: Value) -> Result<()> {
        self.omachine
            .state()
            .set(key, value)
            .await
            .map_err(|err| McpError::Transport(format!("state.set '{key}' failed: {err}")))
    }

    async fn state_delete(&self, key: &str) -> Result<()> {
        self.omachine
            .state()
            .delete(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.delete '{key}' failed: {err}")))
    }

    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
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

    async fn head_blob(&self, id: &BlobId) -> Result<bool> {
        match self.omachine.blobs().head(id).await {
            Ok(_) => Ok(true),
            Err(GatewayError::NotFound(_)) => Ok(false),
            Err(err) => Err(McpError::Transport(format!(
                "blob head '{id}' failed: {err}"
            ))),
        }
    }

    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId> {
        let receipt = self
            .omachine
            .blobs()
            .upload(blob)
            .await
            .map_err(|err| McpError::Transport(format!("blob upload failed: {err}")))?;
        Ok(receipt.id)
    }

    async fn sync_capability_groups(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        self.sender
            .sync_capabilities(groups)
            .await
            .map_err(|err| McpError::Transport(format!("capabilities_sync failed: {err}")))
    }

    async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        self.sender
            .sync_skills(skills)
            .await
            .map_err(|err| McpError::Transport(format!("skills_sync failed: {err}")))
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
