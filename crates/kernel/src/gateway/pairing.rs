// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-use hashed pairing ticket store (`kernel:auth:pair:<ticket_id>`) backing headless
//! Device-A → Device-B QR onboarding with atomic single-use redemption and TTL enforcement.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::Duration;

use proto::SourceId;
use proto::identity::PairingTicketSummary;
use serde::{Deserialize, Serialize};

use crate::error::{KernelError, Result};
use crate::gateway::auth::{TokenPolicy, parse_sha256_hex, sha256_digest};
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
    /// Grants Data Plane WebSocket access (`WS /v1/data`).
    pub allow_data: bool,
    /// Grants Control Plane RPC and blob access (`POST /v1/control`, `/v1/blobs`).
    pub allow_control: bool,
    /// Grants Capability Plane reverse node access (`WS /v1/capability`).
    pub allow_capability: bool,
}

impl PairingPolicy {
    /// Creates an open, full three-plane peer pairing policy (recommended default for personal devices).
    #[must_use]
    pub const fn full_peer() -> Self {
        Self {
            source_id: None,
            allow_data: true,
            allow_control: true,
            allow_capability: true,
        }
    }

    /// Creates a full three-plane pairing policy with an optional pinned `SourceId`.
    #[must_use]
    pub const fn full(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: true,
            allow_capability: true,
        }
    }

    /// Creates a Data-Plane-only pairing policy (e.g. restricted IM bridges or chat-only surfaces).
    #[must_use]
    pub const fn data_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: false,
            allow_capability: false,
        }
    }

    /// Creates a Capability-Plane-only pairing policy (e.g. remote `o-machine-node` devices).
    #[must_use]
    pub const fn capability_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: false,
            allow_control: false,
            allow_capability: true,
        }
    }
}

impl From<TokenPolicy> for PairingPolicy {
    fn from(policy: TokenPolicy) -> Self {
        Self {
            source_id: Some(policy.source_id),
            allow_data: policy.allow_data,
            allow_control: policy.allow_control,
            allow_capability: policy.allow_capability,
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
            allow_data: self.policy.allow_data,
            allow_control: self.policy.allow_control,
            allow_capability: self.policy.allow_capability,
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

    pub(super) async fn create(
        &self,
        state: &dyn StateStore,
        policy: PairingPolicy,
        ttl: Duration,
        label: Option<String>,
        now_ms: i64,
    ) -> Result<(PairingTicketSummary, String)> {
        if ttl < MIN_PAIRING_TTL || ttl > MAX_PAIRING_TTL {
            return Err(KernelError::InvalidArgument(format!(
                "pairing ttl must be between {}s and {}s",
                MIN_PAIRING_TTL.as_secs(),
                MAX_PAIRING_TTL.as_secs()
            )));
        }
        if !policy.allow_data && !policy.allow_control && !policy.allow_capability {
            return Err(KernelError::InvalidArgument(
                "pairing policy must grant at least one plane permission".to_owned(),
            ));
        }

        let ticket_id = generate_random_secret("pair_", 12);
        let code = generate_random_secret("om_pair_", 16);
        let digest = sha256_digest(code.as_bytes());
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        let expires_at = now_ms.saturating_add(ttl_ms);

        let persisted = PersistedPairingRecord {
            ticket_id: ticket_id.clone(),
            code_sha256_hex: encode_hex(&digest),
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
        {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|r| r.expires_at > now_ms);
            guard.push(rec);
        }
        Ok((summary, code))
    }

    pub(super) fn list_active(&self, now_ms: i64) -> Vec<PairingTicketSummary> {
        let mut guard = self
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|r| r.expires_at > now_ms);
        guard.iter().map(PairingRecord::summary).collect()
    }

    pub(super) async fn revoke(&self, state: &dyn StateStore, ticket_id: &str) -> Result<bool> {
        let removed = {
            let mut guard = self
                .records
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = guard.len();
            guard.retain(|r| r.ticket_id != ticket_id);
            guard.len() != before
        };
        let state_key = format!("{PAIRING_STATE_PREFIX}{ticket_id}");
        state.delete(&state_key).await?;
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
        let _ = state.delete(&state_key).await;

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
        let rows = state.scan(PAIRING_STATE_PREFIX, 1024).await?;
        let mut loaded = Vec::new();
        for (key, raw) in rows {
            let Ok(persisted) = serde_json::from_value::<PersistedPairingRecord>(raw) else {
                let _ = state.delete(&key).await;
                continue;
            };
            if persisted.expires_at <= now_ms {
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

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
