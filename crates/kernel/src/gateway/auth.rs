// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SHA-256 bearer-token hashing, constant-time digest verification,
//! and `StateStore`-backed hot-reloadable `TokenStore`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use proto::control::{
    BlobDisposition, BlobPresignReceipt, BlobPresignRequest, DEFAULT_BLOB_PRESIGN_TTL_SECS,
    MAX_BLOB_PRESIGN_TTL_SECS, MIN_BLOB_PRESIGN_TTL_SECS, TokenWhoami,
};
use proto::permissions::{
    CreateTokenRequest, CreatedToken, ExtensionPermissions, MAX_TOKEN_ROTATE_GRACE_SECS,
    MAX_TOKEN_TTL_SECS, RotateTokenRequest, RotatedToken,
};
pub use proto::permissions::{TokenPolicy, TokenSummary};
use proto::signal::{RuntimeChangeKind, Signal, TokenRevocationReason};
use proto::{BlobId, ExtensionId, SourceId};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::identity::{SigningKeySecret, generate_random_secret};
use crate::store::StateStore;

/// `StateStore` key prefix storing hashed [`PersistedTokenRecord`] entries (`kernel:auth:token:<id>`).
pub(super) const TOKEN_STATE_PREFIX: &str = "kernel:auth:token:";
const UNSET_TIMESTAMP: i64 = i64::MIN;
const BLOB_PRESIGN_DOMAIN: &[u8] = b"o-machine:blob-presign-v1\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobTicketPayload {
    /// Target content-addressed `BlobId`.
    b: String,
    /// Issuing token ID (verified live against `TokenStore` on every access).
    t: String,
    /// Unix-ms expiration timestamp of this ticket.
    e: i64,
    /// Bound HTTP download disposition (`inline` or `attachment`).
    d: BlobDisposition,
}

/// Verified bearer token credentials returned by [`Gateway::authenticate_with_revocation`].
#[derive(Clone)]
pub struct AuthenticatedToken {
    /// Stable token identifier (`tok_*`, `dev_*`, or `mem:*`).
    pub id: String,
    /// Authorized source identity, plane access mask, label, and optional extension permissions.
    pub policy: TokenPolicy,
    /// Live cancellation handle fired immediately upon revocation, replacement, or expiry purge.
    pub revoked: CancelToken,
    /// Optional Unix-ms creation timestamp (`None` for legacy records created before tracking).
    pub created_at: Option<i64>,
    /// Optional Unix-ms expiration timestamp (`None` = non-expiring).
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for AuthenticatedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthenticatedToken")
            .field("id", &self.id)
            .field("source_id", &self.policy.source_id)
            .field("planes", &self.policy.planes)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("revoked", &self.revoked.is_cancelled())
            .finish()
    }
}

/// Unforgeable proof of authenticated and authorized Blob Plane access.
///
/// Captures the backing token's live revocation handle and optional expiration so streaming blob
/// transfers check liveness in `O(1)` per chunk without re-hashing the bearer secret.
#[derive(Clone)]
pub struct BlobAccessGrant {
    revoked: CancelToken,
    expires_at: Option<i64>,
}

impl BlobAccessGrant {
    pub(super) fn new(revoked: CancelToken, expires_at: Option<i64>) -> Self {
        Self {
            revoked,
            expires_at,
        }
    }

    /// Returns `true` while the backing bearer token remains unrevoked and unexpired.
    #[inline]
    #[must_use]
    pub fn is_active(&self, now_ms: i64) -> bool {
        !self.revoked.is_cancelled() && self.expires_at.is_none_or(|exp| now_ms < exp)
    }
}

impl std::fmt::Debug for BlobAccessGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobAccessGrant")
            .field("expires_at", &self.expires_at)
            .field("revoked", &self.revoked.is_cancelled())
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTokenRecord {
    id: String,
    sha256_hex: String,
    policy: TokenPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
}

#[derive(Clone)]
struct TokenRecord {
    id: String,
    digest: [u8; 32],
    policy: TokenPolicy,
    persisted: bool,
    created_at: Option<i64>,
    last_used_at: Arc<AtomicI64>,
    last_persisted_used_at: Arc<AtomicI64>,
    expires_at: Option<i64>,
    revoked: CancelToken,
}

impl TokenRecord {
    fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at.is_some_and(|exp| now_ms >= exp)
    }

    fn current_last_used_at(&self) -> Option<i64> {
        let raw = self.last_used_at.load(Ordering::Relaxed);
        (raw != UNSET_TIMESTAMP).then_some(raw)
    }

    fn summary(&self) -> TokenSummary {
        TokenSummary {
            id: self.id.clone(),
            persisted: self.persisted,
            policy: self.policy.clone(),
            created_at: self.created_at,
            last_used_at: self.current_last_used_at(),
            expires_at: self.expires_at,
        }
    }
}

/// Thread-safe bearer-token directory storing only 32-byte SHA-256 digests and verifying
/// incoming tokens in constant time per record without exposing plaintext secrets in RAM.
#[derive(Default)]
pub(super) struct TokenStore {
    records: RwLock<Vec<TokenRecord>>,
    op_lock: tokio::sync::Mutex<()>,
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

#[derive(Debug, Clone)]
pub(super) struct RevokedTokenInfo {
    token_id: String,
    source_id: SourceId,
}

#[derive(Debug, Clone)]
pub(super) struct ExternalExtensionTokenEntry {
    pub(super) persisted: bool,
    pub(super) token_ids: Vec<String>,
    pub(super) label: Option<String>,
    pub(super) permissions: ExtensionPermissions,
}

struct RevocationCleanup {
    pin_owners: Vec<String>,
    pruned_ext_peers: Vec<ExtensionId>,
}

impl TokenStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn set_memory_token(
        &self,
        raw_token: &str,
        policy: TokenPolicy,
        now_ms: i64,
    ) -> Result<Option<RevokedTokenInfo>> {
        if raw_token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        validate_token_policy(&policy)?;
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
        let replaced = if let Some(existing) = records
            .iter_mut()
            .find(|rec| !rec.persisted && (ct_eq_32(&rec.digest, &digest) || rec.id == id))
        {
            let info = RevokedTokenInfo {
                token_id: existing.id.clone(),
                source_id: existing.policy.source_id.clone(),
            };
            existing.revoked.cancel();
            existing.digest = digest;
            existing.policy = policy;
            existing.revoked = CancelToken::new();
            Some(info)
        } else {
            records.push(TokenRecord {
                id,
                digest,
                policy,
                persisted: false,
                created_at: Some(now_ms),
                last_used_at: Arc::new(AtomicI64::new(UNSET_TIMESTAMP)),
                last_persisted_used_at: Arc::new(AtomicI64::new(UNSET_TIMESTAMP)),
                expires_at: None,
                revoked: CancelToken::new(),
            });
            None
        };
        Ok(replaced)
    }

    pub(super) fn revoke_memory_token(&self, raw_token: &str) -> Option<RevokedTokenInfo> {
        if raw_token.is_empty() {
            return None;
        }
        let digest = sha256_digest(raw_token.as_bytes());
        let removed: Vec<(RevokedTokenInfo, CancelToken)> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            records.retain(|rec| {
                if !rec.persisted && ct_eq_32(&rec.digest, &digest) {
                    matched.push((
                        RevokedTokenInfo {
                            token_id: rec.id.clone(),
                            source_id: rec.policy.source_id.clone(),
                        },
                        rec.revoked.clone(),
                    ));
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
        removed.into_iter().next().map(|(info, _)| info)
    }

    pub(super) fn authenticate_with_revocation(
        &self,
        raw_token: &str,
        now_ms: i64,
    ) -> Result<AuthenticatedToken> {
        let candidate = sha256_digest(raw_token.as_bytes());
        let records = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut matched: Option<(AuthenticatedToken, bool, Arc<AtomicI64>)> = None;
        for rec in records.iter() {
            if ct_eq_32(&candidate, &rec.digest) {
                matched = Some((
                    AuthenticatedToken {
                        id: rec.id.clone(),
                        policy: rec.policy.clone(),
                        revoked: rec.revoked.clone(),
                        created_at: rec.created_at,
                        expires_at: rec.expires_at,
                    },
                    rec.is_expired(now_ms),
                    Arc::clone(&rec.last_used_at),
                ));
            }
        }

        if raw_token.is_empty() {
            return Err(KernelError::Unauthorized("missing bearer token".to_owned()));
        }
        let Some((auth, expired, last_used_at)) = matched else {
            return Err(KernelError::Unauthorized("invalid bearer token".to_owned()));
        };
        if expired {
            return Err(KernelError::Unauthorized(
                "bearer token has expired".to_owned(),
            ));
        }
        last_used_at.fetch_max(now_ms, Ordering::Relaxed);
        Ok(auth)
    }

    pub(super) fn authenticate_with_id(
        &self,
        raw_token: &str,
        now_ms: i64,
    ) -> Result<(String, TokenPolicy)> {
        self.authenticate_with_revocation(raw_token, now_ms)
            .map(|auth| (auth.id, auth.policy))
    }

    pub(super) fn authenticate(&self, raw_token: &str, now_ms: i64) -> Result<TokenPolicy> {
        self.authenticate_with_id(raw_token, now_ms)
            .map(|(_, policy)| policy)
    }

    /// Looks up a live, unrevoked, unexpired bearer token by its stable `id` (used for live
    /// revocation verification of stateless Ed25519-signed blob download tickets).
    pub(super) fn lookup_active_by_id(&self, id: &str, now_ms: i64) -> Result<AuthenticatedToken> {
        let records = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = records.iter().find(|rec| rec.id == id) else {
            return Err(KernelError::Unauthorized(
                "issuing bearer token is no longer active".to_owned(),
            ));
        };
        if rec.revoked.is_cancelled() || rec.is_expired(now_ms) {
            return Err(KernelError::Unauthorized(
                "issuing bearer token has been revoked or expired".to_owned(),
            ));
        }
        rec.last_used_at.fetch_max(now_ms, Ordering::Relaxed);
        Ok(AuthenticatedToken {
            id: rec.id.clone(),
            policy: rec.policy.clone(),
            revoked: rec.revoked.clone(),
            created_at: rec.created_at,
            expires_at: rec.expires_at,
        })
    }

    pub(super) async fn put_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
        created_at: i64,
        expires_at: Option<i64>,
    ) -> Result<(TokenSummary, Vec<RevokedTokenInfo>)> {
        let _op = self.op_lock.lock().await;
        self.put_persisted_token_locked(state, id, digest, policy, created_at, expires_at)
            .await
    }

    pub(super) async fn put_persisted_token_checked(
        &self,
        state: &dyn StateStore,
        caller: &AuthenticatedToken,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
        created_at: i64,
    ) -> Result<(TokenSummary, Vec<RevokedTokenInfo>)> {
        validate_token_id(id)?;
        validate_token_policy(&policy)?;
        if caller.expires_at.is_some() {
            return Err(KernelError::Unauthorized(
                "expiring bearer token cannot persist non-expiring tokens via token.put".to_owned(),
            ));
        }
        if !caller.policy.planes.contains(policy.planes) {
            return Err(KernelError::Unauthorized(format!(
                "caller planes '{}' cannot grant broader planes '{}'",
                caller.policy.planes, policy.planes
            )));
        }

        let _op = self.op_lock.lock().await;
        let existing_planes = {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            records
                .iter()
                .find(|rec| rec.persisted && rec.id == id)
                .map(|rec| rec.policy.planes)
        };
        if let Some(prev_planes) = existing_planes
            && !caller.policy.planes.contains(prev_planes)
        {
            return Err(KernelError::Unauthorized(format!(
                "caller planes '{}' cannot overwrite token '{id}' with planes '{prev_planes}'",
                caller.policy.planes
            )));
        }
        self.put_persisted_token_locked(state, id, digest, policy, created_at, None)
            .await
    }

    async fn put_persisted_token_locked(
        &self,
        state: &dyn StateStore,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
        created_at: i64,
        expires_at: Option<i64>,
    ) -> Result<(TokenSummary, Vec<RevokedTokenInfo>)> {
        validate_token_id(id)?;
        validate_token_policy(&policy)?;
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
            created_at: Some(created_at),
            last_used_at: None,
            expires_at,
        };
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.set_typed(&key, &record).await?;

        let new_rec = TokenRecord {
            id: id.to_owned(),
            digest,
            policy,
            persisted: true,
            created_at: Some(created_at),
            last_used_at: Arc::new(AtomicI64::new(UNSET_TIMESTAMP)),
            last_persisted_used_at: Arc::new(AtomicI64::new(UNSET_TIMESTAMP)),
            expires_at,
            revoked: CancelToken::new(),
        };
        let summary = new_rec.summary();
        let replaced_records: Vec<(RevokedTokenInfo, CancelToken)> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut replaced = Vec::new();
            // Replace any previous record for `id` and drop any in-memory shadow sharing `digest`.
            records.retain(|rec| {
                if rec.id == id || (!rec.persisted && ct_eq_32(&rec.digest, &digest)) {
                    replaced.push((
                        RevokedTokenInfo {
                            token_id: rec.id.clone(),
                            source_id: rec.policy.source_id.clone(),
                        },
                        rec.revoked.clone(),
                    ));
                    false
                } else {
                    true
                }
            });
            records.push(new_rec);
            replaced
        };
        for (_, revoked) in &replaced_records {
            revoked.cancel();
        }
        let replaced_infos = replaced_records.into_iter().map(|(info, _)| info).collect();
        Ok((summary, replaced_infos))
    }

    async fn tighten_persisted_expiry_locked(
        &self,
        state: &dyn StateStore,
        id: &str,
        new_expires_at: i64,
    ) -> Result<Option<i64>> {
        let snapshot = {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            records
                .iter()
                .find(|rec| rec.persisted && rec.id == id)
                .cloned()
        };
        let Some(rec) = snapshot else {
            return Ok(None);
        };
        let effective = rec
            .expires_at
            .map_or(new_expires_at, |cur| cur.min(new_expires_at));
        let persisted = PersistedTokenRecord {
            id: rec.id.clone(),
            sha256_hex: hex_encode(&rec.digest),
            policy: rec.policy.clone(),
            created_at: rec.created_at,
            last_used_at: rec.current_last_used_at(),
            expires_at: Some(effective),
        };
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.set_typed(&key, &persisted).await?;

        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(live) = records
            .iter_mut()
            .find(|r| r.persisted && r.id == id && ct_eq_32(&r.digest, &rec.digest))
        {
            live.expires_at = Some(effective);
            if let Some(used) = persisted.last_used_at {
                live.last_persisted_used_at
                    .fetch_max(used, Ordering::Relaxed);
            }
        }
        Ok(Some(effective))
    }

    pub(super) async fn rotate_persisted_token(
        &self,
        state: &dyn StateStore,
        caller_token_id: &str,
        caller_check: Option<&AuthenticatedToken>,
        req: RotateTokenRequest,
        now_ms: i64,
    ) -> Result<(RotatedToken, Vec<RevokedTokenInfo>)> {
        let requested_expires_at = compute_expires_at(now_ms, req.ttl_secs)?;
        let grace_secs = req.grace_secs.unwrap_or(0);
        if grace_secs > MAX_TOKEN_ROTATE_GRACE_SECS {
            return Err(KernelError::InvalidArgument(format!(
                "grace_secs ({grace_secs}) must not exceed {MAX_TOKEN_ROTATE_GRACE_SECS}"
            )));
        }

        let target_id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(caller_token_id);

        let _op = self.op_lock.lock().await;
        let (policy, existing_exp, expired) = {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(rec) = records.iter().find(|rec| rec.id == target_id) else {
                return Err(KernelError::NotFound(format!(
                    "persisted bearer token '{target_id}' not found"
                )));
            };
            if !rec.persisted {
                return Err(KernelError::InvalidArgument(format!(
                    "in-memory token '{target_id}' cannot be rotated"
                )));
            }
            (rec.policy.clone(), rec.expires_at, rec.is_expired(now_ms))
        };
        if expired {
            return Err(KernelError::Unauthorized(format!(
                "bearer token '{target_id}' has already expired"
            )));
        }

        if let Some(caller) = caller_check
            && target_id != caller.id
            && !caller.policy.planes.contains(policy.planes)
        {
            return Err(KernelError::Unauthorized(format!(
                "caller planes '{}' cannot rotate token '{target_id}' with planes '{}'",
                caller.policy.planes, policy.planes
            )));
        }

        // Preserve existing expiry when `req.ttl_secs` is omitted; enforce monotonic TTL cap when
        // the caller itself is an expiring token.
        let new_expires_at = requested_expires_at.or(existing_exp);
        if let Some(caller) = caller_check
            && let Some(cap) = caller.expires_at
            && new_expires_at.is_none_or(|exp| exp > cap)
        {
            return Err(KernelError::Unauthorized(
                "expiring bearer token cannot extend token expiration beyond its own expires_at"
                    .to_owned(),
            ));
        }

        let new_id = generate_random_secret("tok_", 12);
        let new_secret = generate_random_secret("om_tok_", 32);
        let new_digest = sha256_digest(new_secret.as_bytes());
        let (summary, _) = self
            .put_persisted_token_locked(state, &new_id, new_digest, policy, now_ms, new_expires_at)
            .await?;

        let (previous_expires_at, revoked_previous) = self
            .finalize_rotation_previous_locked(state, target_id, &new_id, grace_secs, now_ms)
            .await?;

        Ok((
            RotatedToken {
                token: new_secret,
                summary,
                previous_id: target_id.to_owned(),
                previous_expires_at,
            },
            revoked_previous,
        ))
    }

    async fn finalize_rotation_previous_locked(
        &self,
        state: &dyn StateStore,
        target_id: &str,
        new_id: &str,
        grace_secs: u64,
        now_ms: i64,
    ) -> Result<(Option<i64>, Vec<RevokedTokenInfo>)> {
        let step_res = if grace_secs == 0 {
            self.revoke_persisted_token_locked(state, target_id)
                .await
                .map(|revoked| (None, revoked))
        } else {
            let grace_ms = i64::try_from(grace_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
            let grace_deadline = now_ms.saturating_add(grace_ms);
            self.tighten_persisted_expiry_locked(state, target_id, grace_deadline)
                .await
                .map(|effective| (effective, Vec::new()))
        };
        match step_res {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                if let Err(rb_err) = self.revoke_persisted_token_locked(state, new_id).await {
                    tracing::warn!(
                        new_id = %new_id,
                        error = %rb_err,
                        "failed to roll back newly minted replacement token after rotation error"
                    );
                }
                Err(err)
            }
        }
    }

    pub(super) async fn flush_last_used(
        &self,
        state: &dyn StateStore,
        min_interval_ms: i64,
        now_ms: i64,
    ) -> Result<usize> {
        let _op = self.op_lock.lock().await;
        let dirty: Vec<(TokenRecord, i64)> = {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            records
                .iter()
                .filter(|rec| rec.persisted && !rec.is_expired(now_ms))
                .filter_map(|rec| {
                    let live = rec.last_used_at.load(Ordering::Relaxed);
                    if live == UNSET_TIMESTAMP {
                        return None;
                    }
                    let persisted = rec.last_persisted_used_at.load(Ordering::Relaxed);
                    let needs_flush = persisted == UNSET_TIMESTAMP
                        || live.saturating_sub(persisted) >= min_interval_ms;
                    needs_flush.then(|| (rec.clone(), live))
                })
                .collect()
        };

        let mut flushed = 0_usize;
        for (rec, used_ms) in dirty {
            let key = format!("{TOKEN_STATE_PREFIX}{}", rec.id);
            let Some(mut stored) = state.get_typed::<PersistedTokenRecord>(&key).await? else {
                continue;
            };
            if stored.sha256_hex != hex_encode(&rec.digest) {
                continue;
            }
            if stored.last_used_at.is_some_and(|prev| prev >= used_ms) {
                rec.last_persisted_used_at
                    .fetch_max(used_ms, Ordering::Relaxed);
                continue;
            }
            stored.last_used_at = Some(used_ms);
            state.set_typed(&key, &stored).await?;
            rec.last_persisted_used_at
                .fetch_max(used_ms, Ordering::Relaxed);
            flushed += 1;
        }
        Ok(flushed)
    }

    pub(super) async fn purge_expired(
        &self,
        state: &dyn StateStore,
        now_ms: i64,
    ) -> Result<Vec<RevokedTokenInfo>> {
        let _op = self.op_lock.lock().await;
        let expired: Vec<(RevokedTokenInfo, bool, CancelToken)> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut removed = Vec::new();
            records.retain(|rec| {
                if rec.is_expired(now_ms) {
                    removed.push((
                        RevokedTokenInfo {
                            token_id: rec.id.clone(),
                            source_id: rec.policy.source_id.clone(),
                        },
                        rec.persisted,
                        rec.revoked.clone(),
                    ));
                    false
                } else {
                    true
                }
            });
            removed
        };

        let mut out = Vec::with_capacity(expired.len());
        for (info, persisted, revoked) in expired {
            if persisted {
                let key = format!("{TOKEN_STATE_PREFIX}{}", info.token_id);
                if let Err(err) = state.delete(&key).await {
                    tracing::warn!(token_id = %info.token_id, error = %err, "failed to prune expired token from state store");
                }
            }
            revoked.cancel();
            out.push(info);
        }
        Ok(out)
    }

    pub(super) async fn revoke_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
        caller_check: Option<&AuthenticatedToken>,
    ) -> Result<Vec<RevokedTokenInfo>> {
        validate_token_id(id)?;
        let _op = self.op_lock.lock().await;
        if let Some(caller) = caller_check
            && id != caller.id
        {
            let target_planes = {
                let records = self
                    .records
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                records
                    .iter()
                    .find(|rec| rec.persisted && rec.id == id)
                    .map(|rec| rec.policy.planes)
            };
            if let Some(planes) = target_planes
                && !caller.policy.planes.contains(planes)
            {
                return Err(KernelError::Unauthorized(format!(
                    "caller planes '{}' cannot revoke token '{id}' with planes '{planes}'",
                    caller.policy.planes
                )));
            }
        }
        self.revoke_persisted_token_locked(state, id).await
    }

    async fn revoke_persisted_token_locked(
        &self,
        state: &dyn StateStore,
        id: &str,
    ) -> Result<Vec<RevokedTokenInfo>> {
        validate_token_id(id)?;
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.delete(&key).await?;

        let removed: Vec<(RevokedTokenInfo, CancelToken)> = {
            let mut records = self
                .records
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched = Vec::new();
            records.retain(|rec| {
                if rec.id == id {
                    matched.push((
                        RevokedTokenInfo {
                            token_id: rec.id.clone(),
                            source_id: rec.policy.source_id.clone(),
                        },
                        rec.revoked.clone(),
                    ));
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
        Ok(removed.into_iter().map(|(info, _)| info).collect())
    }

    pub(super) async fn reload_from_state(
        &self,
        state: &dyn StateStore,
        now_ms: i64,
    ) -> Result<(usize, Vec<ExtensionId>)> {
        let _op = self.op_lock.lock().await;
        let rows = state.scan_all(TOKEN_STATE_PREFIX).await?;
        let mut loaded = Vec::with_capacity(rows.len());
        let mut expired_keys = Vec::new();
        let mut expired_ext_ids = Vec::new();
        for (key, val) in rows {
            let parsed: PersistedTokenRecord =
                serde_json::from_value(val).map_err(|err| KernelError::Store {
                    kind: crate::error::StoreErrorKind::Serialization,
                    message: format!("corrupt persisted token record: {err}"),
                })?;
            validate_token_policy(&parsed.policy).map_err(|err| KernelError::Store {
                kind: crate::error::StoreErrorKind::Serialization,
                message: format!("invalid persisted token policy for '{}': {err}", parsed.id),
            })?;
            if parsed.expires_at.is_some_and(|exp| now_ms >= exp) {
                if let Some(ext_id) = parsed.policy.source_id.extension_id() {
                    expired_ext_ids.push(ext_id);
                }
                expired_keys.push(key);
                continue;
            }
            let digest = parse_sha256_hex(&parsed.sha256_hex)?;
            let last_used = parsed.last_used_at.unwrap_or(UNSET_TIMESTAMP);
            loaded.push(TokenRecord {
                id: parsed.id,
                digest,
                policy: parsed.policy,
                persisted: true,
                created_at: parsed.created_at,
                last_used_at: Arc::new(AtomicI64::new(last_used)),
                last_persisted_used_at: Arc::new(AtomicI64::new(last_used)),
                expires_at: parsed.expires_at,
                revoked: CancelToken::new(),
            });
        }
        for key in expired_keys {
            let _ = state.delete(&key).await;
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
        Ok((count, expired_ext_ids))
    }

    pub(super) fn len(&self, now_ms: i64) -> usize {
        self.records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|rec| !rec.is_expired(now_ms))
            .count()
    }

    pub(super) fn has_source_id(&self, source_id: &SourceId, now_ms: i64) -> bool {
        self.records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|rec| !rec.is_expired(now_ms) && &rec.policy.source_id == source_id)
    }

    pub(super) fn list_summaries(&self, now_ms: i64) -> Vec<TokenSummary> {
        let mut list: Vec<TokenRecord> = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|rec| !rec.is_expired(now_ms))
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.into_iter().map(|rec| rec.summary()).collect()
    }

    /// Aggregates active unexpired extension-scoped tokens grouped by [`ExtensionId`] for
    /// kernel-owned `ext.list` / `ext.get` directory projection.
    pub(super) fn list_extension_tokens(
        &self,
        now_ms: i64,
    ) -> BTreeMap<ExtensionId, ExternalExtensionTokenEntry> {
        let mut active: Vec<TokenRecord> = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|rec| !rec.is_expired(now_ms) && rec.policy.extension.is_some())
            .cloned()
            .collect();
        active.sort_by(|a, b| a.id.cmp(&b.id));

        let mut out: BTreeMap<ExtensionId, ExternalExtensionTokenEntry> = BTreeMap::new();
        for rec in active {
            let Some(perms) = rec.policy.extension else {
                continue;
            };
            let ext_id = perms.extension_id.clone();
            out.entry(ext_id)
                .and_modify(|entry| {
                    entry.persisted |= rec.persisted;
                    entry.token_ids.push(rec.id.clone());
                    if entry.label.is_none() {
                        entry.label.clone_from(&rec.policy.label);
                    }
                })
                .or_insert_with(|| ExternalExtensionTokenEntry {
                    persisted: rec.persisted,
                    token_ids: vec![rec.id],
                    label: rec.policy.label,
                    permissions: perms,
                });
        }
        out
    }
}

impl Gateway {
    /// Installs or updates an in-memory bearer token hashed via SHA-256 (handy for embedders and tests).
    pub fn set_memory_token(&self, token: impl AsRef<str>, policy: TokenPolicy) -> Result<()> {
        let is_ext = policy.extension.is_some();
        if let Some(replaced) =
            self.tokens
                .set_memory_token(token.as_ref(), policy, self.clock.now_ms())?
        {
            self.run_revocation_cleanup_sync(
                self.finalize_revoked_tokens_sync(&[replaced], TokenRevocationReason::Replaced),
            );
        }
        if is_ext {
            self.notify_runtime_changed(RuntimeChangeKind::Extensions);
        }
        Ok(())
    }

    /// Revokes an in-memory bearer token if present (never removes persisted tokens), immediately
    /// evicts any live Data/Extension sessions bound to it, and broadcasts `Signal::TokenRevoked`.
    pub fn revoke_memory_token(&self, token: &str) -> bool {
        let Some(revoked) = self.tokens.revoke_memory_token(token) else {
            return false;
        };
        self.run_revocation_cleanup_sync(
            self.finalize_revoked_tokens_sync(&[revoked], TokenRevocationReason::Revoked),
        );
        true
    }

    /// Persists a SHA-256-hashed bearer token under `id` in [`StateStore`] and activates it immediately.
    ///
    /// If `id` replaces an existing persisted token (or shadows an in-memory token), active
    /// Data/Extension sessions bound to the previous token record are evicted immediately and
    /// `Signal::TokenRevoked` (`Replaced`) is published on `SignalBus`.
    pub async fn put_token(&self, id: &str, token: &str, policy: TokenPolicy) -> Result<()> {
        if token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let is_ext = policy.extension.is_some();
        let digest = sha256_digest(token.as_bytes());
        let (_, replaced) = self
            .tokens
            .put_persisted_token(
                self.state.as_ref(),
                id,
                digest,
                policy,
                self.clock.now_ms(),
                None,
            )
            .await?;
        self.run_revocation_cleanup_async(
            self.finalize_revoked_tokens_sync(&replaced, TokenRevocationReason::Replaced),
        )
        .await;
        if is_ext {
            self.notify_runtime_changed(RuntimeChangeKind::Extensions);
        }
        Ok(())
    }

    pub(super) async fn put_token_digest_for_caller(
        &self,
        caller: &AuthenticatedToken,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
    ) -> Result<()> {
        let is_ext = policy.extension.is_some();
        let (_, replaced) = self
            .tokens
            .put_persisted_token_checked(
                self.state.as_ref(),
                caller,
                id,
                digest,
                policy,
                self.clock.now_ms(),
            )
            .await?;
        self.run_revocation_cleanup_async(
            self.finalize_revoked_tokens_sync(&replaced, TokenRevocationReason::Replaced),
        )
        .await;
        if is_ext {
            self.notify_runtime_changed(RuntimeChangeKind::Extensions);
        }
        Ok(())
    }

    /// Mints and persists a brand-new 256-bit scoped bearer token directly without a pairing ticket.
    pub async fn create_token(&self, req: CreateTokenRequest) -> Result<CreatedToken> {
        self.create_token_inner(None, req).await
    }

    pub(super) async fn create_token_for_caller(
        &self,
        caller: &AuthenticatedToken,
        req: CreateTokenRequest,
    ) -> Result<CreatedToken> {
        self.create_token_inner(Some(caller), req).await
    }

    async fn create_token_inner(
        &self,
        caller: Option<&AuthenticatedToken>,
        req: CreateTokenRequest,
    ) -> Result<CreatedToken> {
        let now_ms = self.clock.now_ms();
        let expires_at = compute_expires_at(now_ms, req.ttl_secs)?;
        if let Some(caller) = caller {
            if !caller.policy.planes.contains(req.planes) {
                return Err(KernelError::Unauthorized(format!(
                    "caller planes '{}' cannot mint broader planes '{}'",
                    caller.policy.planes, req.planes
                )));
            }
            if let Some(cap) = caller.expires_at
                && expires_at.is_none_or(|exp| exp > cap)
            {
                return Err(KernelError::Unauthorized(
                    "expiring bearer token cannot mint a token that outlives its own expires_at"
                        .to_owned(),
                ));
            }
        }

        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let policy = TokenPolicy {
            source_id: req.source_id,
            planes: req.planes,
            label,
            extension: req.extension,
        };
        validate_token_policy(&policy)?;

        let id = generate_random_secret("tok_", 12);
        let secret = generate_random_secret("om_tok_", 32);
        let digest = sha256_digest(secret.as_bytes());
        let (summary, _) = self
            .tokens
            .put_persisted_token(self.state.as_ref(), &id, digest, policy, now_ms, expires_at)
            .await?;
        let is_ext = summary.policy.extension.is_some();
        tracing::info!(
            token_id = %summary.id,
            source_id = %summary.policy.source_id,
            planes = %summary.policy.planes,
            expires_at = ?summary.expires_at,
            "persisted bearer token created"
        );
        if is_ext {
            self.notify_runtime_changed(RuntimeChangeKind::Extensions);
        }
        Ok(CreatedToken {
            token: secret,
            summary,
        })
    }

    /// Atomically rotates a persisted bearer token (or the caller's own token when `req.id` is `None`).
    ///
    /// Persists the replacement token before revoking or tightening the previous token so storage
    /// failures never lock the operator out (and rolls back the replacement if step 2 fails).
    /// When `req.ttl_secs` is `None`, the target token's existing `expires_at` is preserved.
    pub async fn rotate_token(
        &self,
        caller_token_id: &str,
        req: RotateTokenRequest,
    ) -> Result<RotatedToken> {
        self.rotate_token_inner(caller_token_id, None, req).await
    }

    pub(super) async fn rotate_token_for_caller(
        &self,
        caller: &AuthenticatedToken,
        req: RotateTokenRequest,
    ) -> Result<RotatedToken> {
        self.rotate_token_inner(&caller.id, Some(caller), req).await
    }

    async fn rotate_token_inner(
        &self,
        caller_token_id: &str,
        caller_check: Option<&AuthenticatedToken>,
        req: RotateTokenRequest,
    ) -> Result<RotatedToken> {
        let now_ms = self.clock.now_ms();
        let grace_secs = req.grace_secs.unwrap_or(0);
        let (rotated, revoked_prev) = self
            .tokens
            .rotate_persisted_token(
                self.state.as_ref(),
                caller_token_id,
                caller_check,
                req,
                now_ms,
            )
            .await?;
        self.run_revocation_cleanup_async(
            self.finalize_revoked_tokens_sync(&revoked_prev, TokenRevocationReason::Rotated),
        )
        .await;
        tracing::info!(
            previous_id = %rotated.previous_id,
            new_id = %rotated.summary.id,
            source_id = %rotated.summary.policy.source_id,
            grace_secs,
            "persisted bearer token rotated"
        );
        Ok(rotated)
    }

    /// Returns non-secret summaries of all currently active, unexpired bearer tokens.
    #[must_use]
    pub fn list_token_summaries(&self) -> Vec<TokenSummary> {
        self.tokens.list_summaries(self.clock.now_ms())
    }

    /// Persists dirty `last_used_at` timestamps to [`StateStore`] for tokens whose in-memory
    /// activity advanced by at least `min_interval_ms` since the last flush.
    pub async fn flush_token_usage(&self, min_interval_ms: i64) -> Result<usize> {
        self.tokens
            .flush_last_used(self.state.as_ref(), min_interval_ms, self.clock.now_ms())
            .await
    }

    /// Purges expired bearer tokens from [`StateStore`] and live memory, evicting any lingering
    /// sessions authenticated by those tokens and publishing `Signal::TokenRevoked` (`Expired`).
    pub async fn purge_expired_tokens(&self) -> Result<usize> {
        let expired = self
            .tokens
            .purge_expired(self.state.as_ref(), self.clock.now_ms())
            .await?;
        let count = expired.len();
        self.run_revocation_cleanup_async(
            self.finalize_revoked_tokens_sync(&expired, TokenRevocationReason::Expired),
        )
        .await;
        Ok(count)
    }

    /// Revokes a persisted bearer token by `id` from [`StateStore`] and live memory, immediately
    /// evicts any active Data/Extension sessions authenticated by that token, and broadcasts
    /// `Signal::TokenRevoked` (`Revoked`).
    pub async fn revoke_token(&self, id: &str) -> Result<bool> {
        self.revoke_token_inner(id, None).await
    }

    pub(super) async fn revoke_token_for_caller(
        &self,
        caller: &AuthenticatedToken,
        id: &str,
    ) -> Result<bool> {
        self.revoke_token_inner(id, Some(caller)).await
    }

    async fn revoke_token_inner(
        &self,
        id: &str,
        caller_check: Option<&AuthenticatedToken>,
    ) -> Result<bool> {
        let revoked = self
            .tokens
            .revoke_persisted_token(self.state.as_ref(), id, caller_check)
            .await?;
        self.run_revocation_cleanup_async(
            self.finalize_revoked_tokens_sync(&revoked, TokenRevocationReason::Revoked),
        )
        .await;
        Ok(!revoked.is_empty())
    }

    fn finalize_revoked_tokens_sync(
        &self,
        revoked: &[RevokedTokenInfo],
        reason: TokenRevocationReason,
    ) -> RevocationCleanup {
        let now_ms = self.clock.now_ms();
        let sup = self.extension_supervisor();
        let mut pin_owners = Vec::new();
        let mut pruned_ext_peers = Vec::new();
        let mut notify_extensions = false;
        for info in revoked {
            pin_owners.extend(self.evict_sessions_for_token_sync(&info.token_id));
            let has_other_active_tokens = self.tokens.has_source_id(&info.source_id, now_ms);
            self.signals.publish_fact_with(|| Signal::TokenRevoked {
                token_id: info.token_id.clone(),
                source_id: info.source_id.clone(),
                reason,
                has_other_active_tokens,
            });
            if !has_other_active_tokens && let Some(ext_id) = info.source_id.extension_id() {
                let is_supervised = sup.as_ref().is_some_and(|s| s.is_supervised(&ext_id));
                if !is_supervised {
                    let _ = self.remove_extension_peer_from_memory(&ext_id);
                    pruned_ext_peers.push(ext_id);
                    notify_extensions = true;
                }
            }
        }
        if notify_extensions {
            self.notify_runtime_changed(RuntimeChangeKind::Extensions);
        }
        RevocationCleanup {
            pin_owners,
            pruned_ext_peers,
        }
    }

    fn run_revocation_cleanup_sync(&self, cleanup: RevocationCleanup) {
        for owner in cleanup.pin_owners {
            self.spawn_clear_remote_skill_pins(owner);
        }
        for ext_id in cleanup.pruned_ext_peers {
            self.spawn_clear_extension_peer_state(ext_id);
        }
    }

    async fn run_revocation_cleanup_async(&self, cleanup: RevocationCleanup) {
        for owner in cleanup.pin_owners {
            self.skills.clear_remote_skill_pins(&owner).await;
        }
        for ext_id in cleanup.pruned_ext_peers {
            self.clear_extension_peer_state(&ext_id).await;
        }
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

    /// Returns the total count of currently active unexpired bearer tokens (persisted + in-memory).
    #[inline]
    pub fn token_count(&self) -> usize {
        self.tokens.len(self.clock.now_ms())
    }

    /// Validates `token` in constant time per stored digest and returns its [`TokenPolicy`].
    pub fn authenticate(&self, token: &str) -> Result<TokenPolicy> {
        self.tokens.authenticate(token, self.clock.now_ms())
    }

    /// Validates `token` in constant time and returns its full [`AuthenticatedToken`] metadata,
    /// including its live revocation handle and expiration timestamp.
    pub fn authenticate_with_revocation(&self, token: &str) -> Result<AuthenticatedToken> {
        self.tokens
            .authenticate_with_revocation(token, self.clock.now_ms())
    }

    /// Builds a redacted self-introspection [`TokenWhoami`] for an authenticated Control Plane caller.
    #[must_use]
    pub fn whoami(&self, caller: &AuthenticatedToken) -> TokenWhoami {
        TokenWhoami {
            token_id: caller.id.clone(),
            source_id: caller.policy.source_id.clone(),
            label: caller.policy.label.clone(),
            planes: caller.policy.planes,
            extension: caller.policy.extension.clone(),
            created_at: caller.created_at,
            expires_at: caller.expires_at,
            machine_id: self.machine_id(),
        }
    }

    /// Mints a stateless, short-lived Ed25519-signed download ticket for `req.id` bound strictly
    /// to `(blob_id, caller.id, expires_at_ms, req.disposition)`.
    pub async fn presign_blob_ticket(
        &self,
        caller: &AuthenticatedToken,
        req: &BlobPresignRequest,
    ) -> Result<BlobPresignReceipt> {
        let _grant = self.authorize_blob(caller)?;
        let ttl_secs = req.ttl_secs.unwrap_or(DEFAULT_BLOB_PRESIGN_TTL_SECS);
        if !(MIN_BLOB_PRESIGN_TTL_SECS..=MAX_BLOB_PRESIGN_TTL_SECS).contains(&ttl_secs) {
            return Err(KernelError::InvalidArgument(format!(
                "ttl_secs ({ttl_secs}) must be within {MIN_BLOB_PRESIGN_TTL_SECS}..={MAX_BLOB_PRESIGN_TTL_SECS}"
            )));
        }
        let _meta = self.blobs.head(&req.id).await?;

        let now_ms = self.clock.now_ms();
        let ttl_ms = i64::try_from(ttl_secs.saturating_mul(1000)).unwrap_or(i64::MAX);
        let requested_exp = now_ms.saturating_add(ttl_ms);
        let expires_at_ms = caller
            .expires_at
            .map_or(requested_exp, |cap| cap.min(requested_exp));
        if expires_at_ms <= now_ms {
            return Err(KernelError::Unauthorized(
                "bearer token has expired".to_owned(),
            ));
        }

        let payload = BlobTicketPayload {
            b: req.id.to_string(),
            t: caller.id.clone(),
            e: expires_at_ms,
            d: req.disposition,
        };
        let payload_json = serde_json::to_vec(&payload).map_err(|err| {
            KernelError::InvalidArgument(format!("encode blob ticket payload: {err}"))
        })?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);
        let signing_msg = build_blob_ticket_signing_bytes(&payload_b64);
        let sig = self.with_ticket_signing_key(|key| key.sign_bytes(&signing_msg));
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        let ticket = format!("{payload_b64}.{sig_b64}");
        let url_path = format!("/v1/blobs/{}?ticket={ticket}", req.id);

        Ok(BlobPresignReceipt {
            id: req.id.clone(),
            url_path,
            ticket,
            expires_at_ms,
            disposition: req.disposition,
        })
    }

    /// Verifies a stateless Ed25519-signed `?ticket=` query parameter against `expected_blob_id`,
    /// ticket expiration, and **live `TokenStore` revocation** of the issuing bearer token.
    pub fn verify_blob_ticket(
        &self,
        raw_ticket: &str,
        expected_blob_id: &BlobId,
    ) -> Result<(BlobAccessGrant, BlobDisposition)> {
        let trimmed = raw_ticket.trim();
        let Some((payload_b64, sig_b64)) = trimmed.split_once('.') else {
            return Err(KernelError::Unauthorized(
                "malformed blob download ticket".to_owned(),
            ));
        };
        if payload_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
            return Err(KernelError::Unauthorized(
                "malformed blob download ticket".to_owned(),
            ));
        }
        let sig_vec = URL_SAFE_NO_PAD.decode(sig_b64).map_err(|_| {
            KernelError::Unauthorized("invalid blob download ticket signature encoding".to_owned())
        })?;
        let sig_bytes: [u8; 64] = sig_vec.try_into().map_err(|_| {
            KernelError::Unauthorized("invalid blob download ticket signature length".to_owned())
        })?;

        let signing_msg = build_blob_ticket_signing_bytes(payload_b64);
        let valid_sig =
            self.with_ticket_signing_key(|key| key.verify_bytes(&signing_msg, &sig_bytes));
        if !valid_sig {
            return Err(KernelError::Unauthorized(
                "invalid blob download ticket signature".to_owned(),
            ));
        }

        let payload_bytes = URL_SAFE_NO_PAD.decode(payload_b64).map_err(|_| {
            KernelError::Unauthorized("invalid blob download ticket payload encoding".to_owned())
        })?;
        let payload: BlobTicketPayload = serde_json::from_slice(&payload_bytes).map_err(|_| {
            KernelError::Unauthorized("invalid blob download ticket payload".to_owned())
        })?;

        if payload.b != expected_blob_id.as_str() {
            return Err(KernelError::Unauthorized(
                "blob download ticket is not valid for this blob".to_owned(),
            ));
        }
        let now_ms = self.clock.now_ms();
        if now_ms >= payload.e {
            return Err(KernelError::Unauthorized(
                "blob download ticket has expired".to_owned(),
            ));
        }

        let auth = self.tokens.lookup_active_by_id(&payload.t, now_ms)?;
        let _ = self.authorize_blob(&auth)?;
        let effective_exp = auth.expires_at.map_or(payload.e, |cap| cap.min(payload.e));
        Ok((
            BlobAccessGrant::new(auth.revoked, Some(effective_exp)),
            payload.d,
        ))
    }

    fn with_ticket_signing_key<R>(&self, f: impl FnOnce(&SigningKeySecret) -> R) -> R {
        let guard = self
            .identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref() {
            Some(live) => f(&live.signing_key),
            None => f(&self.fallback_ticket_key),
        }
    }
}

fn build_blob_ticket_signing_bytes(payload_b64: &str) -> Vec<u8> {
    let mut msg = Vec::with_capacity(BLOB_PRESIGN_DOMAIN.len() + payload_b64.len());
    msg.extend_from_slice(BLOB_PRESIGN_DOMAIN);
    msg.extend_from_slice(payload_b64.as_bytes());
    msg
}

fn validate_token_policy(policy: &TokenPolicy) -> Result<()> {
    policy.validate().map_err(KernelError::InvalidArgument)
}

fn compute_expires_at(now_ms: i64, ttl_secs: Option<u64>) -> Result<Option<i64>> {
    let Some(secs) = ttl_secs else {
        return Ok(None);
    };
    if secs == 0 || secs > MAX_TOKEN_TTL_SECS {
        return Err(KernelError::InvalidArgument(format!(
            "ttl_secs ({secs}) must be within 1..={MAX_TOKEN_TTL_SECS}"
        )));
    }
    let delta_ms = i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX);
    Ok(Some(now_ms.saturating_add(delta_ms)))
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
