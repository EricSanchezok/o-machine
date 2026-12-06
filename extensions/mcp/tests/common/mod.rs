// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared zero-I/O test double ([`InMemoryMcpHostPort`]) strictly scoped to `extensions/mcp/tests/`.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use om_ext_mcp::{McpError, McpHostPort, Result};
use proto::capability::CapabilityGroup;
use proto::event::BlobData;
use proto::skill::RemoteSkillSpec;
use proto::{BlobId, SourceId, Value};
use sha2::{Digest as _, Sha256};

/// Lightweight in-memory [`McpHostPort`] for unit tests (zero network or disk I/O),
/// with redacted [`fmt::Debug`] so secret values never appear in test failure output.
pub(crate) struct InMemoryMcpHostPort {
    source_id: SourceId,
    state: RwLock<BTreeMap<String, Value>>,
    secrets: RwLock<BTreeMap<String, String>>,
    blobs: RwLock<BTreeMap<BlobId, BlobData>>,
    groups: RwLock<Vec<CapabilityGroup>>,
    skills: RwLock<Vec<RemoteSkillSpec>>,
}

impl fmt::Debug for InMemoryMcpHostPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state_count = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let secret_keys: Vec<String> = self
            .secrets
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        f.debug_struct("InMemoryMcpHostPort")
            .field("source_id", &self.source_id)
            .field("state_count", &state_count)
            .field("secret_keys", &secret_keys)
            .finish_non_exhaustive()
    }
}

impl InMemoryMcpHostPort {
    /// Constructs a new [`InMemoryMcpHostPort`] with the given `source_id`.
    #[must_use]
    pub(crate) fn new(source_id: SourceId) -> Self {
        Self {
            source_id,
            state: RwLock::new(BTreeMap::new()),
            secrets: RwLock::new(BTreeMap::new()),
            blobs: RwLock::new(BTreeMap::new()),
            groups: RwLock::new(Vec::new()),
            skills: RwLock::new(Vec::new()),
        }
    }

    /// Returns the number of stored secret entries.
    #[must_use]
    pub(crate) fn secret_count(&self) -> usize {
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
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0)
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

    async fn head_blob(&self, id: &BlobId) -> Result<bool> {
        Ok(self
            .blobs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id))
    }

    async fn upload_blob(&self, blob: BlobData) -> Result<BlobId> {
        let digest = Sha256::digest(&blob.bytes);
        let mut hex = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut hex, "{b:02x}");
        }
        let id = BlobId::new(format!("sha256:{hex}"))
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

    async fn sync_skills(&self, skills: Vec<RemoteSkillSpec>) -> Result<()> {
        *self
            .skills
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = skills;
        Ok(())
    }
}
