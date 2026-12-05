// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable cryptographic identity (KERI-inspired pre-rotation log), mutable signed
//! identity profile, live challenge proofs, and optional offline Ed25519 verification (`verify` feature).

#[cfg(feature = "verify")]
pub mod verify;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::{MachineId, SourceId};

/// Maximum decoded byte length accepted by Control Plane `"identity.sign"` (`64 KiB`).
pub const MAX_IDENTITY_SIGN_BYTES: usize = 65_536;

/// Maximum ASCII length of an [`IdentitySignRequest::purpose`] tag (`1..=64` ASCII `[a-z0-9_.-]`).
pub const MAX_IDENTITY_SIGN_PURPOSE_LEN: usize = 64;

/// Validates a domain-separated signing purpose label (`1..=64` ASCII `[a-z0-9_.-]`).
#[inline]
#[must_use]
pub fn is_valid_sign_purpose(purpose: &str) -> bool {
    !purpose.is_empty()
        && purpose.len() <= MAX_IDENTITY_SIGN_PURPOSE_LEN
        && purpose.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Discriminated key lifecycle transition inside an [`IdentityLog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyEventKind {
    /// Sequence 0 genesis event establishing [`MachineId`] and the first hot/cold key pair.
    Inception {
        /// Base64URL-encoded 32-byte Ed25519 online signing public key.
        signing_key: String,
        /// Base64URL-encoded 32-byte SHA-256 commitment to the offline next recovery public key.
        next_key_hash: String,
    },
    /// Sequence >= 1 rotation event signed by the previously pre-committed offline recovery key.
    Rotate {
        /// Base64URL-encoded 32-byte SHA-256 hash of the immediately preceding [`KeyEvent`].
        prev_hash: String,
        /// Base64URL-encoded 32-byte Ed25519 recovery public key matching `prev.next_key_hash`.
        revealed_recovery_key: String,
        /// Base64URL-encoded 32-byte replacement Ed25519 online signing public key.
        signing_key: String,
        /// Base64URL-encoded 32-byte SHA-256 commitment to the subsequent offline recovery key.
        next_key_hash: String,
    },
}

/// Single hash-chained, Ed25519-signed key lifecycle event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    /// Strictly monotonic zero-based event sequence number (`0` = inception, `1..` = rotations).
    pub seq: u64,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Event body carrying public keys and commitments.
    #[serde(flatten)]
    pub kind: KeyEventKind,
    /// Base64URL-encoded 64-byte Ed25519 signature over the domain-separated canonical payload.
    pub signature: String,
}

/// Self-certifying, verifiable hash-chained key history for an O-Machine instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityLog {
    /// Immutable self-certifying machine identifier derived from `events[0]`.
    pub machine_id: MachineId,
    /// Ordered sequence of key lifecycle events starting with `seq == 0` (`Inception`).
    pub events: Vec<KeyEvent>,
}

/// Mutable human-readable metadata and advertised reachability endpoints of an O-Machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProfile {
    /// Immutable machine identifier this profile belongs to.
    pub machine_id: MachineId,
    /// Strictly monotonic profile revision number (defends against stale replay).
    pub version: u64,
    /// Optional human-friendly display name (e.g. `"Eric's O-Machine"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional human-readable handle or domain alias (e.g. `"eric.dev"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Ordered advertised transport endpoints (LAN, public HTTPS, future tunnels/relays).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    /// Last modification timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

/// [`IdentityProfile`] authenticated by the machine's current active Ed25519 signing key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIdentityProfile {
    /// Mutable profile payload.
    pub profile: IdentityProfile,
    /// Base64URL-encoded 64-byte Ed25519 signature produced by the active signing key.
    pub signature: String,
}

/// Explicit three-state patch for nullable fields (omitted = unchanged, `null` = clear, value = set).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum FieldPatch<T> {
    /// Leave the existing value untouched.
    #[default]
    Unchanged,
    /// Clear the existing value to `None`.
    Clear,
    /// Replace the existing value with `T`.
    Set(T),
}

impl<T> FieldPatch<T> {
    /// Returns `true` when this field should not be modified.
    #[inline]
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }
}

impl<T: Serialize> Serialize for FieldPatch<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Unchanged | Self::Clear => serializer.serialize_none(),
            Self::Set(val) => serializer.serialize_some(val),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for FieldPatch<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match Option::<T>::deserialize(deserializer)? {
            None => Ok(Self::Clear),
            Some(val) => Ok(Self::Set(val)),
        }
    }
}

/// Partial update for mutable [`IdentityProfile`] fields.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProfilePatch {
    /// Update or clear `display_name`.
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub display_name: FieldPatch<String>,
    /// Update or clear `handle` (alias or domain).
    #[serde(default, skip_serializing_if = "FieldPatch::is_unchanged")]
    pub handle: FieldPatch<String>,
    /// Replace advertised `endpoints` list when `Some`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<String>>,
}

/// Live liveness proof binding a caller-chosen `nonce` to the machine's active Ed25519 signing key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityChallengeProof {
    /// Machine identifier asserting possession of the active private key.
    pub machine_id: MachineId,
    /// Caller-supplied random challenge nonce echoed back verbatim.
    pub nonce: String,
    /// Timestamp in Unix epoch milliseconds when the proof was signed.
    pub signed_at: i64,
    /// Base64URL-encoded 64-byte Ed25519 signature over `(machine_id, nonce, signed_at)`.
    pub signature: String,
}

/// Complete public verifiable identity snapshot returned by `GET /v1/identity` and pairing redemption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentitySnapshot {
    /// Immutable self-certifying machine identifier.
    pub machine_id: MachineId,
    /// Full hash-chained key history proving current active signing key.
    pub log: IdentityLog,
    /// Signed mutable profile carrying `display_name`, `handle`, and `endpoints`.
    pub profile: SignedIdentityProfile,
    /// Optional real-time challenge signature when caller supplied a `nonce`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<IdentityChallengeProof>,
}

/// Request payload for Control Plane `"identity.sign"` (domain-separated HSM signing under the
/// machine's active Ed25519 key without ever exposing private key material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentitySignRequest {
    /// Application-defined domain tag scoped beneath the caller's authoritative `source_id`
    /// (`1..=64` ASCII `[a-z0-9_.-]`, e.g. `"peer.cert"` or `"peer.envelope"`).
    pub purpose: String,
    /// Unpadded `Base64URL`-encoded payload bytes (`<= 64 KiB`) to hash and sign.
    pub payload_b64: String,
}

impl IdentitySignRequest {
    /// Constructs an [`IdentitySignRequest`] encoding `payload` as unpadded `Base64URL`.
    #[must_use]
    pub fn from_bytes(purpose: impl Into<String>, payload: &[u8]) -> Self {
        Self {
            purpose: purpose.into(),
            payload_b64: URL_SAFE_NO_PAD.encode(payload),
        }
    }

    /// Validates `purpose` and decodes `payload_b64`, enforcing [`MAX_IDENTITY_SIGN_BYTES`].
    pub fn decode_validated(&self) -> Result<(String, Vec<u8>), String> {
        let purpose = self.purpose.trim();
        if !is_valid_sign_purpose(purpose) {
            return Err(format!("invalid identity.sign purpose '{}'", self.purpose));
        }
        let decoded = URL_SAFE_NO_PAD
            .decode(self.payload_b64.trim())
            .map_err(|err| format!("invalid base64url 'payload_b64': {err}"))?;
        if decoded.len() > MAX_IDENTITY_SIGN_BYTES {
            return Err(format!(
                "identity.sign payload exceeds maximum of {MAX_IDENTITY_SIGN_BYTES} bytes (got {})",
                decoded.len()
            ));
        }
        Ok((purpose.to_owned(), decoded))
    }
}

/// Domain-separated Ed25519 signature issued by Control Plane `"identity.sign"`, binding the
/// caller's server-authoritative `source_id`, `purpose`, active `key_seq`, and `SHA-256(payload)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentitySignature {
    /// Self-certifying machine identifier that issued the signature.
    pub machine_id: MachineId,
    /// Active KERI key sequence number (`KeyEvent::seq`) whose signing key produced `signature`.
    pub key_seq: u64,
    /// Server-authoritative caller [`SourceId`] (e.g. `"ext:peer"` or `"cli:macbook"`).
    pub source_id: SourceId,
    /// Domain-separation purpose tag echoed from [`IdentitySignRequest::purpose`].
    pub purpose: String,
    /// Unpadded `Base64URL`-encoded 32-byte `SHA-256(payload)` digest.
    pub payload_sha256: String,
    /// Signing timestamp in Unix epoch milliseconds.
    pub signed_at: i64,
    /// Unpadded `Base64URL`-encoded 64-byte Ed25519 signature over the canonical domain payload.
    pub signature: String,
}
