// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable cryptographic identity (KERI-inspired pre-rotation log), mutable signed
//! identity profile, and single-use QR pairing contracts shared across server, clients, and nodes.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::{MachineId, SourceId};

/// Canonical URI prefix for QR-encodable single-use pairing tickets.
pub const PAIRING_URI_PREFIX: &str = "om://pair?v=1&data=";

/// Current wire schema version for [`PairingTicket`].
pub const PAIRING_TICKET_VERSION: u8 = 1;

/// Failure returned when encoding or parsing a [`PairingTicket`] URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingUriError {
    /// URI does not begin with [`PAIRING_URI_PREFIX`].
    InvalidPrefix,
    /// Ticket schema version is not supported.
    UnsupportedVersion(u8),
    /// `Base64URL` payload could not be decoded.
    InvalidEncoding(String),
    /// JSON payload could not be serialized or deserialized.
    InvalidJson(String),
    /// Decoded ticket failed structural validation.
    InvalidTicket(&'static str),
}

impl fmt::Display for PairingUriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrefix => write!(f, "pairing URI must start with '{PAIRING_URI_PREFIX}'"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported pairing ticket version {v}"),
            Self::InvalidEncoding(msg) => write!(f, "invalid pairing URI encoding: {msg}"),
            Self::InvalidJson(msg) => write!(f, "invalid pairing ticket JSON: {msg}"),
            Self::InvalidTicket(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PairingUriError {}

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

/// Explicit three-state patch for nullable profile fields (omitted = unchanged, `null` = clear, value = set).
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

/// Short-lived, single-use pairing ticket encoded into QR codes (`om://pair?v=1&data=...`).
///
/// Never embeds the issuing device's bearer token or server private key material.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTicket {
    /// Schema version (always [`PAIRING_TICKET_VERSION`]).
    pub version: u8,
    /// Pinned target [`MachineId`] verified offline by the joining device to defeat MITM attacks.
    pub machine_id: MachineId,
    /// Candidate server endpoints the joining device may race to redeem this ticket.
    pub endpoints: Vec<String>,
    /// High-entropy single-use pairing secret redeemed once via `POST /v1/pair/redeem`.
    pub code: String,
    /// Ticket expiration timestamp in Unix epoch milliseconds.
    pub expires_at: i64,
}

impl PairingTicket {
    /// Serializes this ticket into a compact QR-friendly `om://pair?v=1&data=...` URI.
    pub fn to_uri(&self) -> Result<String, PairingUriError> {
        self.validate()?;
        let json = serde_json::to_vec(self)
            .map_err(|err| PairingUriError::InvalidJson(err.to_string()))?;
        let encoded = URL_SAFE_NO_PAD.encode(json);
        Ok(format!("{PAIRING_URI_PREFIX}{encoded}"))
    }

    /// Parses and validates a `om://pair?v=1&data=...` pairing URI.
    pub fn from_uri(uri: &str) -> Result<Self, PairingUriError> {
        let trimmed = uri.trim();
        let Some(encoded) = trimmed.strip_prefix(PAIRING_URI_PREFIX) else {
            return Err(PairingUriError::InvalidPrefix);
        };
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded.trim())
            .map_err(|err| PairingUriError::InvalidEncoding(err.to_string()))?;
        let ticket: Self = serde_json::from_slice(&bytes)
            .map_err(|err| PairingUriError::InvalidJson(err.to_string()))?;
        ticket.validate()?;
        Ok(ticket)
    }

    fn validate(&self) -> Result<(), PairingUriError> {
        if self.version != PAIRING_TICKET_VERSION {
            return Err(PairingUriError::UnsupportedVersion(self.version));
        }
        if self.code.trim().is_empty() {
            return Err(PairingUriError::InvalidTicket(
                "pairing ticket 'code' must not be empty",
            ));
        }
        if self.endpoints.is_empty() {
            return Err(PairingUriError::InvalidTicket(
                "pairing ticket must contain at least one endpoint",
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for PairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingTicket")
            .field("version", &self.version)
            .field("machine_id", &self.machine_id)
            .field("endpoints", &self.endpoints)
            .field("code", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Non-secret metadata for an active unredeemed pairing ticket returned by `pair.list` / `pair.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTicketSummary {
    /// Unique identifier used to inspect or revoke this ticket prior to redemption.
    pub ticket_id: String,
    /// Bound `SourceId` the joining device will receive upon redemption.
    pub source_id: SourceId,
    /// Whether the issued token grants Data Plane access.
    pub allow_data: bool,
    /// Whether the issued token grants Control Plane access.
    pub allow_control: bool,
    /// Whether the issued token grants Capability Plane access.
    pub allow_capability: bool,
    /// Optional human-readable device note (e.g. `"Eric's iPhone 16"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at: i64,
    /// Expiration timestamp in Unix epoch milliseconds.
    pub expires_at: i64,
}

/// Request body sent by a joining device to `POST /v1/pair/redeem`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRedeemRequest {
    /// Single-use pairing secret extracted from [`PairingTicket::code`].
    pub code: String,
    /// Fresh client-generated random nonce for live server key-possession verification.
    pub client_nonce: String,
    /// Optional human-readable device label recorded with the issued token metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
}

impl fmt::Debug for PairingRedeemRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingRedeemRequest")
            .field("code", &"[REDACTED]")
            .field("client_nonce", &self.client_nonce)
            .field("device_label", &self.device_label)
            .finish()
    }
}

/// Response returned by `POST /v1/pair/redeem` carrying the device's independent token and signed server identity.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRedeemResponse {
    /// Newly minted high-entropy bearer token scoped strictly to this joining device.
    pub token: String,
    /// Persisted token identifier enabling future single-device revocation (`token.revoke`).
    pub token_id: String,
    /// Authoritative `SourceId` bound to the issued token.
    pub source_id: SourceId,
    /// Whether Data Plane access is granted.
    pub allow_data: bool,
    /// Whether Control Plane access is granted.
    pub allow_control: bool,
    /// Whether Capability Plane access is granted.
    pub allow_capability: bool,
    /// Verified identity snapshot including the live `proof` signing `client_nonce`.
    pub identity: IdentitySnapshot,
}

impl fmt::Debug for PairingRedeemResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingRedeemResponse")
            .field("token", &"[REDACTED]")
            .field("token_id", &self.token_id)
            .field("source_id", &self.source_id)
            .field("allow_data", &self.allow_data)
            .field("allow_control", &self.allow_control)
            .field("allow_capability", &self.allow_capability)
            .field("identity", &self.identity)
            .finish()
    }
}
