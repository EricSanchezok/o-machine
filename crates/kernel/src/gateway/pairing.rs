// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-use hashed pairing ticket store (`kernel:auth:pair:<ticket_id>`) and peer-symmetric
//! ticket issuance/redemption on [`Gateway`] with collision-free `<kind>:<slug>` derivation.

use std::sync::Mutex;
use std::time::Duration;

use proto::pairing::{
    PAIRING_TICKET_VERSION, PairingRedeemRequest, PairingRedeemResponse, PairingTicket,
    PairingTicketSummary, prepare_pairing_endpoints,
};
use proto::{ExtensionPermissions, PlaneAccess, SourceId};
use serde::{Deserialize, Serialize};

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::{TokenPolicy, ct_eq_32, hex_encode, parse_sha256_hex, sha256_digest};
use crate::gateway::identity::{clean_endpoints, validate_challenge_nonce};
use crate::identity::generate_random_secret;
use crate::store::StateStore;

/// `StateStore` key prefix storing hashed pending pairing tickets (`kernel:auth:pair:<id>`).
pub(super) const PAIRING_STATE_PREFIX: &str = "kernel:auth:pair:";

/// Default pairing ticket time-to-live (`5 minutes`).
pub const DEFAULT_PAIRING_TTL: Duration = Duration::from_mins(5);
/// Minimum allowed pairing ticket TTL (`10 seconds`).
pub const MIN_PAIRING_TTL: Duration = Duration::from_secs(10);
/// Maximum allowed pairing ticket TTL (`24 hours`).
pub const MAX_PAIRING_TTL: Duration = Duration::from_hours(24);

/// Permission template embedded in a single-use pairing ticket.
///
/// When `source_id` is `None` (open peer ticket), the joining device declares its own label and
/// optional `SourceId` during redemption; when `Some(pinned)`, redemption strictly binds `pinned`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPolicy {
    /// Optional pinned `SourceId` (`None` = open peer ticket).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Three-plane authorization mask granted upon redemption.
    pub planes: PlaneAccess,
    /// Optional least-privilege extension permission scope bound to the redeemed token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
}

impl PairingPolicy {
    /// Creates an open, full three-plane peer pairing policy (recommended default for personal devices).
    #[must_use]
    pub const fn full_peer() -> Self {
        Self::full(None)
    }

    /// Creates a full three-plane pairing policy with an optional pinned `SourceId`.
    #[must_use]
    pub const fn full(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::FULL,
            extension: None,
        }
    }

    /// Creates a Data-Plane-only pairing policy (e.g. restricted IM bridges or chat-only surfaces).
    #[must_use]
    pub const fn data_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::DATA_ONLY,
            extension: None,
        }
    }

    /// Creates a Control-Plane-only pairing policy (scripts and monitoring dashboards).
    #[must_use]
    pub const fn control_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::CONTROL_ONLY,
            extension: None,
        }
    }

    /// Creates a least-privilege scoped extension/node pairing policy pinned authoritatively to
    /// `permissions.extension_id.source_id()` (`"ext:<id>"`) over [`PlaneAccess::EXTENSION`].
    #[must_use]
    pub fn extension(permissions: ExtensionPermissions) -> Self {
        Self {
            source_id: Some(permissions.extension_id.source_id()),
            planes: PlaneAccess::EXTENSION,
            extension: Some(permissions),
        }
    }

    /// Validates cross-field authorization invariants mirroring [`TokenPolicy::validate`].
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.planes.is_empty() {
            return Err("pairing policy must grant at least one plane permission".to_owned());
        }
        if let Some(perms) = &self.extension {
            if self.planes != PlaneAccess::EXTENSION {
                return Err(format!(
                    "scoped extension pairing policy must use planes '{}' (got '{}')",
                    PlaneAccess::EXTENSION,
                    self.planes
                ));
            }
            let expected = perms.extension_id.source_id();
            if self.source_id.as_ref() != Some(&expected) {
                return Err(format!(
                    "extension pairing policy source_id must be pinned to canonical '{expected}'"
                ));
            }
            perms.validate()
        } else {
            if self.planes.extension && self.planes != PlaneAccess::FULL {
                return Err(format!(
                    "non-full extension plane pairing policy ('{}') must declare explicit ExtensionPermissions",
                    self.planes
                ));
            }
            Ok(())
        }
    }
}

impl From<TokenPolicy> for PairingPolicy {
    fn from(policy: TokenPolicy) -> Self {
        Self {
            source_id: Some(policy.source_id),
            planes: policy.planes,
            extension: policy.extension,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedPairingRecord {
    ticket_id: String,
    code_sha256_hex: String,
    policy: PairingPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    created_at: i64,
    expires_at: i64,
}

#[derive(Clone)]
struct PairingRecord {
    ticket_id: String,
    digest: [u8; 32],
    policy: PairingPolicy,
    label: Option<String>,
    created_at: i64,
    expires_at: i64,
}

impl PairingRecord {
    fn summary(&self) -> PairingTicketSummary {
        PairingTicketSummary {
            ticket_id: self.ticket_id.clone(),
            source_id: self.policy.source_id.clone(),
            planes: self.policy.planes,
            extension: self.policy.extension.clone(),
            label: self.label.clone(),
            created_at: self.created_at,
            expires_at: self.expires_at,
        }
    }
}

/// Atomically consumed pairing ticket record returned to the redeem handler.
pub(super) struct ConsumedPairing {
    pub(super) ticket_id: String,
    pub(super) policy: PairingPolicy,
    pub(super) label: Option<String>,
}

#[derive(Default)]
pub(super) struct PairingStore {
    records: Mutex<Vec<PairingRecord>>,
}

impl PairingStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    async fn persist_ticket(
        &self,
        state: &dyn StateStore,
        policy: PairingPolicy,
        ticket: &PairingTicket,
        label: Option<String>,
        now_ms: i64,
    ) -> Result<PairingTicketSummary> {
        let ticket_id = generate_random_secret("pair_", 12);
        let digest = sha256_digest(ticket.code.as_bytes());
        let expires_at = ticket.expires_at;
        let persisted = PersistedPairingRecord {
            ticket_id: ticket_id.clone(),
            code_sha256_hex: hex_encode(&digest),
            policy: policy.clone(),
            label: label.clone(),
            created_at: now_ms,
            expires_at,
        };
        let state_key = format!("{PAIRING_STATE_PREFIX}{ticket_id}");
        state.set_typed(&state_key, &persisted).await?;

        let rec = PairingRecord {
            ticket_id,
            digest,
            policy,
            label,
            created_at: now_ms,
            expires_at,
        };
        let summary = rec.summary();
        let expired_ids = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expired = drain_expired_ticket_ids(&mut guard, now_ms);
            guard.push(rec);
            expired
        };
        delete_pairing_state_keys(state, &expired_ids).await;
        Ok(summary)
    }

    pub(super) async fn purge_expired(&self, state: &dyn StateStore, now_ms: i64) -> Result<usize> {
        let expired_ids = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drain_expired_ticket_ids(&mut guard, now_ms)
        };
        let count = expired_ids.len();
        delete_pairing_state_keys(state, &expired_ids).await;
        Ok(count)
    }

    pub(super) fn list_active(&self, now_ms: i64) -> Vec<PairingTicketSummary> {
        let guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|r| r.expires_at > now_ms)
            .map(PairingRecord::summary)
            .collect()
    }

    pub(super) async fn revoke_checked(
        &self,
        state: &dyn StateStore,
        ticket_id: &str,
        caller_planes: proto::permissions::PlaneAccess,
    ) -> Result<bool> {
        let removed = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(idx) = guard.iter().position(|r| r.ticket_id == ticket_id) {
                if !caller_planes.contains(guard[idx].policy.planes) {
                    return Err(KernelError::Unauthorized(format!(
                        "cannot revoke pairing ticket '{ticket_id}' whose planes exceed caller privileges"
                    )));
                }
                guard.swap_remove(idx);
                true
            } else {
                false
            }
        };
        if removed {
            let state_key = format!("{PAIRING_STATE_PREFIX}{ticket_id}");
            state.delete(&state_key).await?;
        }
        Ok(removed)
    }

    pub(super) async fn revoke(&self, state: &dyn StateStore, ticket_id: &str) -> Result<bool> {
        let state_key = format!("{PAIRING_STATE_PREFIX}{ticket_id}");
        state.delete(&state_key).await?;
        let removed = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = guard.len();
            guard.retain(|r| r.ticket_id != ticket_id);
            guard.len() != before
        };
        Ok(removed)
    }

    /// Atomically verifies `code` in constant time, ensures it is unexpired, and removes it
    /// immediately so concurrent double-redeem attempts strictly fail with `Unauthorized`.
    pub(super) async fn consume_by_code(
        &self,
        state: &dyn StateStore,
        code: &str,
        now_ms: i64,
    ) -> Result<ConsumedPairing> {
        if code.trim().is_empty() {
            return Err(KernelError::Unauthorized(
                "invalid or expired pairing code".to_owned(),
            ));
        }
        let candidate = sha256_digest(code.as_bytes());
        let consumed = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut matched_idx: Option<usize> = None;
            for (idx, rec) in guard.iter().enumerate() {
                if ct_eq_32(&rec.digest, &candidate) && matched_idx.is_none() {
                    matched_idx = Some(idx);
                }
            }
            matched_idx.map(|idx| guard.swap_remove(idx))
        };

        let Some(rec) = consumed else {
            return Err(KernelError::Unauthorized(
                "invalid or expired pairing code".to_owned(),
            ));
        };

        let state_key = format!("{PAIRING_STATE_PREFIX}{}", rec.ticket_id);
        state.delete(&state_key).await?;

        if rec.expires_at <= now_ms {
            return Err(KernelError::Unauthorized(
                "pairing ticket has expired".to_owned(),
            ));
        }

        Ok(ConsumedPairing {
            ticket_id: rec.ticket_id,
            policy: rec.policy,
            label: rec.label,
        })
    }

    pub(super) async fn reload_from_state(
        &self,
        state: &dyn StateStore,
        now_ms: i64,
    ) -> Result<usize> {
        let rows = state.scan_all(PAIRING_STATE_PREFIX).await?;
        let mut loaded = Vec::new();
        for (key, raw) in rows {
            let Ok(persisted) = serde_json::from_value::<PersistedPairingRecord>(raw) else {
                let _ = state.delete(&key).await;
                continue;
            };
            if persisted.expires_at <= now_ms || persisted.policy.validate().is_err() {
                let _ = state.delete(&key).await;
                continue;
            }
            let Ok(digest) = parse_sha256_hex(&persisted.code_sha256_hex) else {
                let _ = state.delete(&key).await;
                continue;
            };
            loaded.push(PairingRecord {
                ticket_id: persisted.ticket_id,
                digest,
                policy: persisted.policy,
                label: persisted.label,
                created_at: persisted.created_at,
                expires_at: persisted.expires_at,
            });
        }
        let count = loaded.len();
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = loaded;
        Ok(count)
    }
}

impl Gateway {
    /// Creates a short-lived single-use [`PairingTicket`] (storing only its SHA-256 hash) for
    /// any peer device or startup banner to render as a QR code or copyable URI.
    pub async fn create_pairing_ticket(
        &self,
        policy: PairingPolicy,
        ttl: Option<Duration>,
        label: Option<String>,
        endpoints_override: Option<Vec<String>>,
    ) -> Result<(PairingTicketSummary, PairingTicket)> {
        let (machine_id, default_endpoints) = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity must be initialized before creating pairing tickets"
                        .to_owned(),
                ));
            };
            (
                live.log.machine_id.clone(),
                live.profile.profile.endpoints.clone(),
            )
        };

        let endpoints = clean_endpoints(endpoints_override.unwrap_or(default_endpoints));
        if endpoints.is_empty() {
            return Err(KernelError::InvalidArgument(
                "pairing ticket requires at least one advertised or explicit endpoint".to_owned(),
            ));
        }

        let ttl = ttl.unwrap_or(DEFAULT_PAIRING_TTL);
        if !(MIN_PAIRING_TTL..=MAX_PAIRING_TTL).contains(&ttl) {
            return Err(KernelError::InvalidArgument(format!(
                "pairing ttl must be between {}s and {}s",
                MIN_PAIRING_TTL.as_secs(),
                MAX_PAIRING_TTL.as_secs()
            )));
        }
        policy.validate().map_err(KernelError::InvalidArgument)?;
        let now_ms = self.clock.now_ms();
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        let ticket = PairingTicket {
            version: PAIRING_TICKET_VERSION,
            machine_id,
            endpoints: prepare_pairing_endpoints(&endpoints)
                .map_err(|err| KernelError::InvalidArgument(err.to_string()))?,
            code: generate_random_secret("om_pair_", 16),
            expires_at: now_ms.saturating_add(ttl_ms),
        };
        // A persisted single-use record must always have an encodable redemption URI.
        ticket
            .to_uri()
            .map_err(|err| KernelError::InvalidArgument(err.to_string()))?;
        let summary = self
            .pairings
            .persist_ticket(self.state.as_ref(), policy, &ticket, label, now_ms)
            .await?;
        Ok((summary, ticket))
    }

    /// Lists currently active, unredeemed, unexpired pairing tickets (never exposes secret codes).
    pub fn list_pairing_tickets(&self) -> Vec<PairingTicketSummary> {
        self.pairings.list_active(self.clock.now_ms())
    }

    /// Purges expired pairing tickets from both live memory and [`crate::store::StateStore`].
    pub async fn purge_expired_pairings(&self) -> Result<usize> {
        self.pairings
            .purge_expired(self.state.as_ref(), self.clock.now_ms())
            .await
    }

    /// Revokes an unredeemed pairing ticket by `ticket_id`.
    pub async fn revoke_pairing_ticket(&self, ticket_id: &str) -> Result<bool> {
        self.pairings.revoke(self.state.as_ref(), ticket_id).await
    }

    /// Revokes an unredeemed pairing ticket on behalf of an authenticated Control Plane caller,
    /// enforcing monotonic plane privilege containment (`caller.planes.contains(ticket.planes)`).
    pub(super) async fn revoke_pairing_ticket_for_caller(
        &self,
        caller: &crate::gateway::auth::AuthenticatedToken,
        ticket_id: &str,
    ) -> Result<bool> {
        self.pairings
            .revoke_checked(self.state.as_ref(), ticket_id, caller.policy.planes)
            .await
    }

    /// Atomically consumes a single-use pairing code, mints an independent device-scoped bearer
    /// token, persists its SHA-256 digest and `label` in [`crate::gateway::auth::TokenStore`],
    /// and signs the caller's `client_nonce`.
    pub async fn redeem_pairing_ticket(
        &self,
        req: &PairingRedeemRequest,
    ) -> Result<PairingRedeemResponse> {
        validate_challenge_nonce(&req.client_nonce)?;
        if self.machine_id().is_none() {
            return Err(KernelError::InvalidArgument(
                "machine identity is not initialized".to_owned(),
            ));
        }

        let now_ms = self.clock.now_ms();
        let consumed = match self
            .pairings
            .consume_by_code(self.state.as_ref(), &req.code, now_ms)
            .await
        {
            Ok(consumed) => consumed,
            Err(err) => {
                tracing::warn!(error = %err, "pairing ticket redemption rejected");
                return Err(err);
            }
        };
        let effective_label = normalize_optional_label(req.device_label.as_deref())
            .or_else(|| normalize_optional_label(consumed.label.as_deref()));
        let effective_source_id = self.resolve_redeemed_source_id(
            consumed.policy.source_id,
            req.source_id.clone(),
            req.device_kind.as_deref(),
            effective_label.as_deref(),
            &consumed.ticket_id,
            now_ms,
        )?;
        let token_policy = TokenPolicy {
            source_id: effective_source_id,
            planes: consumed.policy.planes,
            label: effective_label,
            extension: consumed.policy.extension,
        };

        let token = generate_random_secret("om_tok_", 32);
        let token_id = format!("dev_{}", consumed.ticket_id);
        self.put_token(&token_id, &token, token_policy.clone())
            .await?;
        let identity = self.identity_snapshot(Some(&req.client_nonce))?;
        tracing::info!(
            ticket_id = %consumed.ticket_id,
            source_id = %token_policy.source_id,
            label = ?token_policy.label,
            planes = %token_policy.planes,
            "pairing ticket redeemed"
        );

        Ok(PairingRedeemResponse {
            token,
            token_id,
            source_id: token_policy.source_id,
            label: token_policy.label,
            planes: token_policy.planes,
            extension: token_policy.extension,
            identity,
        })
    }

    fn resolve_redeemed_source_id(
        &self,
        pinned: Option<SourceId>,
        requested: Option<SourceId>,
        device_kind: Option<&str>,
        effective_label: Option<&str>,
        ticket_id: &str,
        now_ms: i64,
    ) -> Result<SourceId> {
        if let Some(pinned_id) = pinned {
            return Ok(pinned_id);
        }
        if let Some(requested_id) = requested {
            if self.tokens.has_source_id(&requested_id, now_ms) {
                return Err(KernelError::InvalidArgument(format!(
                    "requested source_id '{requested_id}' is already bound to an active device token"
                )));
            }
            return Ok(requested_id);
        }

        let kind_slug = device_kind
            .and_then(slugify_source_segment)
            .unwrap_or_else(|| "device".to_owned());
        let short_suffix = ticket_id
            .strip_prefix("pair_")
            .unwrap_or(ticket_id)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let name_slug = effective_label
            .and_then(slugify_source_segment)
            .unwrap_or_else(|| {
                if short_suffix.is_empty() {
                    "peer".to_owned()
                } else {
                    short_suffix.clone()
                }
            });

        let base = format!("{kind_slug}:{name_slug}");
        let base_id = SourceId::new(&base)?;
        if !self.tokens.has_source_id(&base_id, now_ms) {
            return Ok(base_id);
        }
        for idx in 2_u32..=999 {
            let candidate = SourceId::new(format!("{base}-{idx}"))?;
            if !self.tokens.has_source_id(&candidate, now_ms) {
                return Ok(candidate);
            }
        }
        SourceId::new(format!("{base}-{short_suffix}")).map_err(KernelError::from)
    }
}

fn drain_expired_ticket_ids(records: &mut Vec<PairingRecord>, now_ms: i64) -> Vec<String> {
    let mut expired = Vec::new();
    records.retain(|r| {
        if r.expires_at <= now_ms {
            expired.push(r.ticket_id.clone());
            false
        } else {
            true
        }
    });
    expired
}

async fn delete_pairing_state_keys(state: &dyn StateStore, ticket_ids: &[String]) {
    for ticket_id in ticket_ids {
        let key = format!("{PAIRING_STATE_PREFIX}{ticket_id}");
        if let Err(err) = state.delete(&key).await {
            tracing::warn!(ticket_id, error = %err, "failed to prune expired pairing ticket from state store");
        }
    }
}

fn normalize_optional_label(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect())
}

fn slugify_source_segment(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch == '\'' {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(40).collect())
    }
}
