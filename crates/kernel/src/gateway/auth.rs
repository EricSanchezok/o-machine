// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SHA-256 bearer-token hashing, constant-time digest verification,
//! and `StateStore`-backed hot-reloadable `TokenStore`.

use std::fmt::Write as _;
use std::sync::RwLock;

use proto::SourceId;
pub use proto::permissions::{TokenPolicy, TokenSummary};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::store::StateStore;

/// `StateStore` key prefix storing hashed [`PersistedTokenRecord`] entries (`kernel:auth:token:<id>`).
pub(super) const TOKEN_STATE_PREFIX: &str = "kernel:auth:token:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTokenRecord {
    id: String,
    sha256_hex: String,
    policy: TokenPolicy,
}

#[derive(Clone)]
struct TokenRecord {
    id: String,
    digest: [u8; 32],
    policy: TokenPolicy,
    persisted: bool,
    revoked: CancelToken,
}

/// Thread-safe bearer-token directory storing only 32-byte SHA-256 digests and verifying
/// incoming tokens in constant time per record without exposing plaintext secrets in RAM.
#[derive(Default)]
pub(super) struct TokenStore {
    records: RwLock<Vec<TokenRecord>>,
}

impl std::fmt::Debug for TokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("TokenStore")
            .field("token_count", &count)
            .finish_non_exhaustive()
    }
}

impl TokenStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn set_memory_token(&self, raw_token: &str, policy: TokenPolicy) -> Result<()> {
        if raw_token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let digest = sha256_digest(raw_token.as_bytes());
        let id = format!("mem:{}", hex_encode(&digest[..8]));
        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(conflict) = records
            .iter()
            .find(|rec| rec.persisted && ct_eq_32(&rec.digest, &digest))
        {
            return Err(KernelError::InvalidArgument(format!(
                "in-memory token secret is already assigned to persisted token '{}'",
                conflict.id
            )));
        }
        if let Some(existing) = records
            .iter_mut()
            .find(|rec| !rec.persisted && (ct_eq_32(&rec.digest, &digest) || rec.id == id))
        {
            existing.digest = digest;
            existing.policy = policy;
        } else {
            records.push(TokenRecord {
                id,
                digest,
                policy,
                persisted: false,
                revoked: CancelToken::new(),
            });
        }
        Ok(())
    }

    pub(super) fn revoke_memory_token(&self, raw_token: &str) -> Option<String> {
        if raw_token.is_empty() {
            return None;
        }
        let digest = sha256_digest(raw_token.as_bytes());
        let removed: Vec<(String, CancelToken)> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            records.retain(|rec| {
                if !rec.persisted && ct_eq_32(&rec.digest, &digest) {
                    matched.push((rec.id.clone(), rec.revoked.clone()));
                    false
                } else {
                    true
                }
            });
            matched
        };
        for (_, revoked) in &removed {
            revoked.cancel();
        }
        removed.into_iter().next().map(|(id, _)| id)
    }

    pub(super) fn authenticate_with_revocation(
        &self,
        raw_token: &str,
    ) -> Result<(String, TokenPolicy, CancelToken)> {
        let candidate = sha256_digest(raw_token.as_bytes());
        let records = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut matched: Option<(String, TokenPolicy, CancelToken)> = None;
        for rec in records.iter() {
            if ct_eq_32(&candidate, &rec.digest) {
                matched = Some((rec.id.clone(), rec.policy.clone(), rec.revoked.clone()));
            }
        }

        if raw_token.is_empty() {
            return Err(KernelError::Unauthorized("missing bearer token".to_owned()));
        }
        matched.ok_or_else(|| KernelError::Unauthorized("invalid bearer token".to_owned()))
    }

    pub(super) fn authenticate_with_id(&self, raw_token: &str) -> Result<(String, TokenPolicy)> {
        self.authenticate_with_revocation(raw_token)
            .map(|(id, policy, _)| (id, policy))
    }

    pub(super) fn authenticate(&self, raw_token: &str) -> Result<TokenPolicy> {
        self.authenticate_with_id(raw_token)
            .map(|(_, policy)| policy)
    }

    pub(super) async fn put_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
    ) -> Result<()> {
        validate_token_id(id)?;
        {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(conflict) = records
                .iter()
                .find(|rec| rec.persisted && rec.id != id && ct_eq_32(&rec.digest, &digest))
            {
                return Err(KernelError::InvalidArgument(format!(
                    "bearer token secret is already assigned to persisted token '{}'",
                    conflict.id
                )));
            }
        }

        let record = PersistedTokenRecord {
            id: id.to_owned(),
            sha256_hex: hex_encode(&digest),
            policy: policy.clone(),
        };
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.set_typed(&key, &record).await?;

        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Replace any previous record for `id` and drop any in-memory shadow sharing `digest`.
        records.retain(|rec| rec.id != id && (rec.persisted || !ct_eq_32(&rec.digest, &digest)));
        records.push(TokenRecord {
            id: id.to_owned(),
            digest,
            policy,
            persisted: true,
            revoked: CancelToken::new(),
        });
        Ok(())
    }

    pub(super) async fn revoke_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
    ) -> Result<bool> {
        validate_token_id(id)?;
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.delete(&key).await?;

        let removed: Vec<CancelToken> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            records.retain(|rec| {
                if rec.id == id {
                    matched.push(rec.revoked.clone());
                    false
                } else {
                    true
                }
            });
            matched
        };
        for revoked in &removed {
            revoked.cancel();
        }
        Ok(!removed.is_empty())
    }

    pub(super) async fn reload_from_state(&self, state: &dyn StateStore) -> Result<usize> {
        let rows = state.scan_all(TOKEN_STATE_PREFIX).await?;
        let mut loaded = Vec::with_capacity(rows.len());
        for (_key, val) in rows {
            let parsed: PersistedTokenRecord =
                serde_json::from_value(val).map_err(|err| KernelError::Store {
                    kind: crate::error::StoreErrorKind::Serialization,
                    message: format!("corrupt persisted token record: {err}"),
                })?;
            let digest = parse_sha256_hex(&parsed.sha256_hex)?;
            loaded.push(TokenRecord {
                id: parsed.id,
                digest,
                policy: parsed.policy,
                persisted: true,
                revoked: CancelToken::new(),
            });
        }

        let count = loaded.len();
        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        records.retain(|rec| !rec.persisted);
        for item in loaded {
            records.retain(|rec| !ct_eq_32(&rec.digest, &item.digest));
            records.push(item);
        }
        Ok(count)
    }

    pub(super) fn len(&self) -> usize {
        self.records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub(super) fn has_source_id(&self, source_id: &SourceId) -> bool {
        self.records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|rec| &rec.policy.source_id == source_id)
    }

    pub(super) fn list_summaries(&self) -> Vec<TokenSummary> {
        let mut list: Vec<TokenRecord> = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.into_iter()
            .map(|rec| TokenSummary {
                id: rec.id,
                persisted: rec.persisted,
                policy: rec.policy,
            })
            .collect()
    }
}

impl Gateway {
    /// Installs or updates an in-memory bearer token hashed via SHA-256 (handy for embedders and tests).
    pub fn set_memory_token(&self, token: impl AsRef<str>, policy: TokenPolicy) -> Result<()> {
        self.tokens.set_memory_token(token.as_ref(), policy)
    }

    /// Revokes an in-memory bearer token if present (never removes persisted tokens) and
    /// immediately evicts any live Data/Capability sessions bound to that token.
    pub fn revoke_memory_token(&self, token: &str) -> bool {
        let Some(token_id) = self.tokens.revoke_memory_token(token) else {
            return false;
        };
        for owner in self.evict_sessions_for_token_sync(&token_id) {
            self.spawn_clear_remote_skill_pins(owner);
        }
        true
    }

    /// Persists a SHA-256-hashed bearer token under `id` in [`StateStore`] and activates it immediately.
    pub async fn put_token(&self, id: &str, token: &str, policy: TokenPolicy) -> Result<()> {
        if token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let digest = sha256_digest(token.as_bytes());
        self.tokens
            .put_persisted_token(self.state.as_ref(), id, digest, policy)
            .await
    }

    /// Revokes a persisted bearer token by `id` from [`StateStore`] and live memory, and
    /// immediately evicts any active Data/Capability sessions authenticated by that token.
    pub async fn revoke_token(&self, id: &str) -> Result<bool> {
        let revoked = self
            .tokens
            .revoke_persisted_token(self.state.as_ref(), id)
            .await?;
        if revoked {
            for owner in self.evict_sessions_for_token_sync(id) {
                self.skills.clear_remote_skill_pins(&owner).await;
            }
        }
        Ok(revoked)
    }

    fn evict_sessions_for_token_sync(&self, token_id: &str) -> Vec<String> {
        let data_evicted = self.disconnect_data_sessions_for_token(token_id);
        let (ext_evicted, pin_owners) = self.disconnect_extension_sessions_for_token(token_id);
        if data_evicted > 0 || ext_evicted > 0 {
            tracing::info!(
                token_id,
                data_evicted,
                ext_evicted,
                "evicted active sessions for revoked bearer token"
            );
        }
        pin_owners
    }

    /// Returns the total count of currently active bearer tokens (both persisted and in-memory).
    #[inline]
    pub fn token_count(&self) -> usize {
        self.tokens.len()
    }

    /// Validates `token` in constant time per stored digest and returns its [`TokenPolicy`].
    pub fn authenticate(&self, token: &str) -> Result<TokenPolicy> {
        self.tokens.authenticate(token)
    }
}

fn validate_token_id(id: &str) -> Result<()> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed != id || id.starts_with("mem:") {
        return Err(KernelError::InvalidArgument(
            "token 'id' must be non-empty, trimmed, and must not start with reserved 'mem:'"
                .to_owned(),
        ));
    }
    Ok(())
}

#[inline]
pub(super) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= std::hint::black_box(a[i] ^ b[i]);
    }
    std::hint::black_box(diff) == 0
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(super) fn parse_sha256_hex(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(KernelError::InvalidArgument(
            "sha256_hex must be exactly 64 ASCII hex characters".to_owned(),
        ));
    }
    let mut out = [0_u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let slice = &hex[idx * 2..idx * 2 + 2];
        *slot = u8::from_str_radix(slice, 16).map_err(|_| {
            KernelError::InvalidArgument(
                "sha256_hex contains non-hexadecimal characters".to_owned(),
            )
        })?;
    }
    Ok(out)
}

pub(super) fn sha256_digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
