// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Thin async host-boundary port ([`McpHostPort`]) decoupling `McpManager` completely from
//! `kernel` internals:
//! - Production [`GatewayMcpHostPort`] talks exclusively to `oms` over Control Plane Syscalls
//!   (`state.*`, `secret.*`, `POST /v1/blobs`) and Extension Plane (`CapabilitiesSync`).
//! - [`InMemoryMcpHostPort`] provides a zero-I/O test double for fast unit tests.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use gateway::{ExtensionSender, OMachineClient};
use proto::capability::CapabilityGroup;
use proto::event::BlobData;
use proto::{BlobId, SourceId, Value};
use sha2::{Digest as _, Sha256};

use crate::contract::{McpError, Result};

const STATE_SCAN_LIMIT: usize = 1_024;

/// Minimal async Syscall & Upcall boundary required by [`crate::McpManager`].
#[async_trait]
pub trait McpHostPort: Send + Sync + 'static {
    /// Returns the authoritative [`SourceId`] assigned to this MCP extension (e.g. `"ext:mcp"`).
    fn source_id(&self) -> &SourceId;

    /// Returns the current wall-clock Unix timestamp in milliseconds.
    fn now_ms(&self) -> i64;

    /// Reads one `StateStore` key under `ext:mcp:*`.
    async fn state_get(&self, key: &str) -> Result<Option<Value>>;

    /// Writes one `StateStore` key under `ext:mcp:*`.
    async fn state_set(&self, key: &str, value: Value) -> Result<()>;

    /// Deletes one `StateStore` key under `ext:mcp:*`.
    async fn state_delete(&self, key: &str) -> Result<()>;

    /// Scans all `StateStore` entries matching `prefix` (paginated to completion).
    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>>;

    /// Reads one host `SecretStore` value from the extension's isolated namespace (`"mcp"`).
    async fn secret_get(&self, key: &str) -> Result<Option<String>>;

    /// Writes one host `SecretStore` value into the extension's isolated namespace (`"mcp"`).
    async fn secret_set(&self, key: &str, value: String) -> Result<()>;

    /// Deletes one host `SecretStore` key from the extension's isolated namespace (`"mcp"`).
    async fn secret_delete(&self, key: &str) -> Result<bool>;

    /// Uploads a raw binary attachment to the host `BlobStore` and returns its [`BlobId`].
    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId>;

    /// Atomically publishes the full list of currently active MCP [`CapabilityGroup`]s over
    /// `WS /v1/extension` (`CapabilitiesSync`).
    async fn sync_capability_groups(&self, groups: Vec<CapabilityGroup>) -> Result<()>;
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
            .state_get(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.get '{key}' failed: {err}")))
    }

    async fn state_set(&self, key: &str, value: Value) -> Result<()> {
        self.omachine
            .state_set(key, value)
            .await
            .map_err(|err| McpError::Transport(format!("state.set '{key}' failed: {err}")))
    }

    async fn state_delete(&self, key: &str) -> Result<()> {
        self.omachine
            .state_delete(key)
            .await
            .map_err(|err| McpError::Transport(format!("state.delete '{key}' failed: {err}")))
    }

    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        let entries = self
            .omachine
            .state_scan(prefix, Some(STATE_SCAN_LIMIT))
            .await
            .map_err(|err| McpError::Transport(format!("state.scan '{prefix}' failed: {err}")))?;
        Ok(entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect())
    }

    async fn secret_get(&self, key: &str) -> Result<Option<String>> {
        self.omachine
            .secret_get(None, key)
            .await
            .map_err(|err| McpError::Vault(format!("secret.get '{key}' failed: {err}")))
    }

    async fn secret_set(&self, key: &str, value: String) -> Result<()> {
        self.omachine
            .secret_set(None, key, &value)
            .await
            .map_err(|err| McpError::Vault(format!("secret.set '{key}' failed: {err}")))
    }

    async fn secret_delete(&self, key: &str) -> Result<bool> {
        self.omachine
            .secret_delete(None, key)
            .await
            .map_err(|err| McpError::Vault(format!("secret.delete '{key}' failed: {err}")))
    }

    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId> {
        let receipt = self
            .omachine
            .upload_blob(blob)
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
}

/// Lightweight in-memory [`McpHostPort`] for unit tests (zero network or disk I/O).
#[derive(Debug)]
pub struct InMemoryMcpHostPort {
    source_id: SourceId,
    state: RwLock<BTreeMap<String, Value>>,
    secrets: RwLock<BTreeMap<String, String>>,
    blobs: RwLock<BTreeMap<BlobId, BlobData>>,
    groups: RwLock<Vec<CapabilityGroup>>,
}

impl InMemoryMcpHostPort {
    /// Constructs a new [`InMemoryMcpHostPort`] with the given `source_id`.
    #[must_use]
    pub fn new(source_id: SourceId) -> Self {
        Self {
            source_id,
            state: RwLock::new(BTreeMap::new()),
            secrets: RwLock::new(BTreeMap::new()),
            blobs: RwLock::new(BTreeMap::new()),
            groups: RwLock::new(Vec::new()),
        }
    }

    /// Returns a snapshot of the most recently synced [`CapabilityGroup`] list.
    #[must_use]
    pub fn synced_groups(&self) -> Vec<CapabilityGroup> {
        self.groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the number of stored secret entries.
    #[must_use]
    pub fn secret_count(&self) -> usize {
        self.secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[async_trait]
impl McpHostPort for InMemoryMcpHostPort {
    fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    fn now_ms(&self) -> i64 {
        system_now_ms()
    }

    async fn state_get(&self, key: &str) -> Result<Option<Value>> {
        Ok(self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    async fn state_set(&self, key: &str, value: Value) -> Result<()> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn state_delete(&self, key: &str) -> Result<()> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        Ok(())
    }

    async fn state_scan(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        Ok(self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }

    async fn secret_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned())
    }

    async fn secret_set(&self, key: &str, value: String) -> Result<()> {
        self.secrets
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_owned(), value);
        Ok(())
    }

    async fn secret_delete(&self, key: &str) -> Result<bool> {
        Ok(self
            .secrets
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key)
            .is_some())
    }

    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId> {
        let digest = Sha256::digest(&blob.bytes);
        let mut hex = String::with_capacity(32);
        for b in digest.iter().take(16) {
            let _ = write!(&mut hex, "{b:02x}");
        }
        let id = BlobId::new(format!("blob_{hex}"))
            .map_err(|err| McpError::Transport(err.to_string()))?;
        self.blobs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.clone(), blob);
        Ok(id)
    }

    async fn sync_capability_groups(&self, groups: Vec<CapabilityGroup>) -> Result<()> {
        *self
            .groups
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = groups;
        Ok(())
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
