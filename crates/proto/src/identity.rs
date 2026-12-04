// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable cryptographic identity (KERI-inspired pre-rotation log), mutable signed
//! identity profile, and single-use QR pairing contracts shared across server, clients, and nodes.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::hook::HookPoint;
use crate::id::{MachineId, SourceId};

/// Canonical compact URI prefix for QR-encodable single-use pairing tickets (`om://p/<base64url>`).
pub const PAIRING_URI_PREFIX: &str = "om://p/";

/// Current wire schema version for [`PairingTicket`].
pub const PAIRING_TICKET_VERSION: u8 = 1;

const MAX_EXPIRES_AT_MS: i64 = (1_i64 << 48) - 1;
const COMPACT_CODE_PREFIX: &str = "om_pair_";
const CODE_TAG_UTF8: u8 = 0x00;
const CODE_TAG_OM_PAIR_RAW: u8 = 0x01;
const SCHEME_TAG_RAW: u8 = 0x00;
const SCHEME_TAG_HTTP: u8 = 0x01;
const SCHEME_TAG_HTTPS: u8 = 0x02;

/// Failure returned when encoding or parsing a [`PairingTicket`] URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingUriError {
    /// URI does not begin with [`PAIRING_URI_PREFIX`].
    InvalidPrefix,
    /// Ticket schema version is not supported.
    UnsupportedVersion(u8),
    /// `Base64URL` payload could not be decoded.
    InvalidEncoding(String),
    /// Compact binary ticket frame could not be decoded cleanly.
    InvalidBinary(&'static str),
    /// Decoded ticket failed structural validation.
    InvalidTicket(&'static str),
}

impl fmt::Display for PairingUriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrefix => write!(f, "pairing URI must start with '{PAIRING_URI_PREFIX}'"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported pairing ticket version {v}"),
            Self::InvalidEncoding(msg) => write!(f, "invalid pairing URI encoding: {msg}"),
            Self::InvalidBinary(msg) => write!(f, "invalid pairing ticket binary payload: {msg}"),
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

/// Short-lived, single-use pairing ticket encoded into compact QR URIs (`om://p/<base64url>`).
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
    /// Serializes this ticket into a lossless, compact QR-friendly `om://p/<base64url>` URI.
    pub fn to_uri(&self) -> Result<String, PairingUriError> {
        self.validate()?;
        let mut buf = Vec::with_capacity(96);
        buf.push(self.version);
        buf.extend_from_slice(&self.machine_id.to_sha256_bytes());

        let expires_u64 = u64::try_from(self.expires_at).map_err(|_| {
            PairingUriError::InvalidTicket("pairing expires_at must be non-negative")
        })?;
        buf.extend_from_slice(&expires_u64.to_be_bytes()[2..8]);

        encode_compact_code(&self.code, &mut buf)?;
        encode_compact_endpoints(&self.endpoints, &mut buf)?;

        let encoded = URL_SAFE_NO_PAD.encode(buf);
        Ok(format!("{PAIRING_URI_PREFIX}{encoded}"))
    }

    /// Parses and validates a compact `om://p/<base64url>` pairing URI.
    pub fn from_uri(uri: &str) -> Result<Self, PairingUriError> {
        let trimmed = uri.trim();
        let Some(encoded) = trimmed.strip_prefix(PAIRING_URI_PREFIX) else {
            return Err(PairingUriError::InvalidPrefix);
        };
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded.trim())
            .map_err(|err| PairingUriError::InvalidEncoding(err.to_string()))?;

        let mut cursor = 0_usize;
        let version = read_u8(&bytes, &mut cursor)?;
        if version != PAIRING_TICKET_VERSION {
            return Err(PairingUriError::UnsupportedVersion(version));
        }

        let digest_slice = read_slice(&bytes, &mut cursor, 32)?;
        let mut digest = [0_u8; 32];
        digest.copy_from_slice(digest_slice);
        let machine_id = MachineId::from_sha256_bytes(&digest);

        let exp_slice = read_slice(&bytes, &mut cursor, 6)?;
        let mut exp_bytes = [0_u8; 8];
        exp_bytes[2..8].copy_from_slice(exp_slice);
        let expires_at = i64::try_from(u64::from_be_bytes(exp_bytes))
            .map_err(|_| PairingUriError::InvalidBinary("expires_at overflow"))?;

        let code = decode_compact_code(&bytes, &mut cursor)?;
        let endpoints = decode_compact_endpoints(&bytes, &mut cursor)?;
        if cursor != bytes.len() {
            return Err(PairingUriError::InvalidBinary(
                "unexpected trailing bytes in pairing ticket",
            ));
        }

        let ticket = Self {
            version,
            machine_id,
            endpoints,
            code,
            expires_at,
        };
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
        if self.endpoints.len() > usize::from(u8::MAX) {
            return Err(PairingUriError::InvalidTicket(
                "pairing ticket cannot encode more than 255 endpoints",
            ));
        }
        if !(0..=MAX_EXPIRES_AT_MS).contains(&self.expires_at) {
            return Err(PairingUriError::InvalidTicket(
                "pairing ticket 'expires_at' must be within valid 48-bit epoch millisecond range",
            ));
        }
        Ok(())
    }
}

fn encode_compact_code(code: &str, buf: &mut Vec<u8>) -> Result<(), PairingUriError> {
    if let Some(tail) = code.strip_prefix(COMPACT_CODE_PREFIX)
        && let Ok(raw) = URL_SAFE_NO_PAD.decode(tail)
        && let Ok(len) = u8::try_from(raw.len())
        && !raw.is_empty()
        && URL_SAFE_NO_PAD.encode(&raw) == tail
    {
        buf.push(CODE_TAG_OM_PAIR_RAW);
        buf.push(len);
        buf.extend_from_slice(&raw);
        return Ok(());
    }
    let raw = code.as_bytes();
    let len = u16::try_from(raw.len())
        .map_err(|_| PairingUriError::InvalidTicket("pairing code exceeds 65535 bytes"))?;
    buf.push(CODE_TAG_UTF8);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(raw);
    Ok(())
}

fn decode_compact_code(bytes: &[u8], cursor: &mut usize) -> Result<String, PairingUriError> {
    let tag = read_u8(bytes, cursor)?;
    match tag {
        CODE_TAG_OM_PAIR_RAW => {
            let len = usize::from(read_u8(bytes, cursor)?);
            let raw = read_slice(bytes, cursor, len)?;
            Ok(format!(
                "{COMPACT_CODE_PREFIX}{}",
                URL_SAFE_NO_PAD.encode(raw)
            ))
        }
        CODE_TAG_UTF8 => {
            let len_bytes = read_slice(bytes, cursor, 2)?;
            let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
            let raw = read_slice(bytes, cursor, len)?;
            let s = std::str::from_utf8(raw)
                .map_err(|_| PairingUriError::InvalidBinary("pairing code is not valid UTF-8"))?;
            Ok(s.to_owned())
        }
        _ => Err(PairingUriError::InvalidBinary("unknown pairing code tag")),
    }
}

fn encode_compact_endpoints(
    endpoints: &[String],
    buf: &mut Vec<u8>,
) -> Result<(), PairingUriError> {
    let count = u8::try_from(endpoints.len())
        .map_err(|_| PairingUriError::InvalidTicket("too many endpoints"))?;
    buf.push(count);
    for ep in endpoints {
        let (tag, rest) = if let Some(rest) = ep.strip_prefix("http://") {
            (SCHEME_TAG_HTTP, rest)
        } else if let Some(rest) = ep.strip_prefix("https://") {
            (SCHEME_TAG_HTTPS, rest)
        } else {
            (SCHEME_TAG_RAW, ep.as_str())
        };
        let len = u8::try_from(rest.len()).map_err(|_| {
            PairingUriError::InvalidTicket("pairing endpoint URL exceeds 255 bytes")
        })?;
        buf.push(tag);
        buf.push(len);
        buf.extend_from_slice(rest.as_bytes());
    }
    Ok(())
}

fn decode_compact_endpoints(
    bytes: &[u8],
    cursor: &mut usize,
) -> Result<Vec<String>, PairingUriError> {
    let count = usize::from(read_u8(bytes, cursor)?);
    let mut endpoints = Vec::with_capacity(count);
    for _ in 0..count {
        let tag = read_u8(bytes, cursor)?;
        let len = usize::from(read_u8(bytes, cursor)?);
        let raw = read_slice(bytes, cursor, len)?;
        let rest = std::str::from_utf8(raw)
            .map_err(|_| PairingUriError::InvalidBinary("pairing endpoint is not valid UTF-8"))?;
        let full = match tag {
            SCHEME_TAG_HTTP => format!("http://{rest}"),
            SCHEME_TAG_HTTPS => format!("https://{rest}"),
            SCHEME_TAG_RAW => rest.to_owned(),
            _ => {
                return Err(PairingUriError::InvalidBinary(
                    "unknown pairing endpoint scheme tag",
                ));
            }
        };
        endpoints.push(full);
    }
    Ok(endpoints)
}

fn read_u8(bytes: &[u8], cursor: &mut usize) -> Result<u8, PairingUriError> {
    let byte = *bytes.get(*cursor).ok_or(PairingUriError::InvalidBinary(
        "unexpected end of pairing payload",
    ))?;
    *cursor += 1;
    Ok(byte)
}

fn read_slice<'a>(
    bytes: &'a [u8],
    cursor: &mut usize,
    len: usize,
) -> Result<&'a [u8], PairingUriError> {
    let end = cursor
        .checked_add(len)
        .ok_or(PairingUriError::InvalidBinary(
            "pairing payload length overflow",
        ))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or(PairingUriError::InvalidBinary(
            "unexpected end of pairing payload",
        ))?;
    *cursor = end;
    Ok(slice)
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

/// Three-plane authorization mask shared across tokens, pairing policies, pairing tickets,
/// and paired client machine profiles.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaneAccess {
    /// Grants Data Plane WebSocket access (`WS /v1/data`).
    #[serde(default)]
    pub data: bool,
    /// Grants Control Plane RPC and raw blob access (`POST /v1/control`, `/v1/blobs`).
    #[serde(default)]
    pub control: bool,
    /// Grants Extension Plane WebSocket access (`WS /v1/extension`) for local and remote extensions.
    #[serde(default)]
    pub extension: bool,
}

impl PlaneAccess {
    /// Full three-plane peer access (Data + Control + Extension).
    pub const FULL: Self = Self {
        data: true,
        control: true,
        extension: true,
    };

    /// Conversational Data Plane access only.
    pub const DATA_ONLY: Self = Self {
        data: true,
        control: false,
        extension: false,
    };

    /// Administrative Control Plane access only.
    pub const CONTROL_ONLY: Self = Self {
        data: false,
        control: true,
        extension: false,
    };

    /// Extension Plane access only (local extensions and remote device nodes).
    pub const EXTENSION_ONLY: Self = Self {
        data: false,
        control: false,
        extension: true,
    };

    /// Serde default helper returning [`PlaneAccess::FULL`] for open peer pairing requests.
    #[inline]
    #[must_use]
    pub const fn full() -> Self {
        Self::FULL
    }

    /// Returns `true` when zero planes are enabled.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.data && !self.control && !self.extension
    }
}

impl fmt::Display for PlaneAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (enabled, name) in [
            (self.data, "data"),
            (self.control, "control"),
            (self.extension, "extension"),
        ] {
            if enabled {
                if !first {
                    f.write_str(",")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        if first {
            f.write_str("none")?;
        }
        Ok(())
    }
}

/// Maximum ASCII length of a canonical extension identifier (`1..=30` lowercase `[a-z0-9_-]`).
pub const MAX_EXTENSION_ID_LEN: usize = 30;

/// Returns `true` when `id` is `1..=30` lowercase ASCII `[a-z0-9_-]` characters.
#[inline]
#[must_use]
pub fn is_valid_extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_EXTENSION_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Upcall registration permissions granted to an extension token.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpcallAccess {
    /// Permit registering [`crate::capability::CapabilityGroup`] tools.
    #[serde(default)]
    pub capability: bool,
    /// Permit registering synchronous boundary hooks on allowed [`HookPoint`]s.
    #[serde(default)]
    pub hook: bool,
    /// Permit subscribing to asynchronous [`crate::observe::ObserveEvent`] streams.
    #[serde(default)]
    pub observe: bool,
    /// Permit registering allowed Control Plane `<namespace>.*` handlers.
    #[serde(default)]
    pub control: bool,
}

impl UpcallAccess {
    /// Zero Upcall permissions.
    pub const NONE: Self = Self {
        capability: false,
        hook: false,
        observe: false,
        control: false,
    };

    /// Full Upcall permissions across all four slots.
    pub const FULL: Self = Self {
        capability: true,
        hook: true,
        observe: true,
        control: true,
    };
}

/// Host Syscall permissions granted to an extension token over the Control Plane.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyscallAccess {
    /// Permit namespace-isolated `state.*` KV (`ext:<id>:*`) and `BlobStore` operations.
    #[serde(default)]
    pub storage: bool,
    /// Permit `timeline.{submit,cancel}`, read-only `event.list`, and `bot.{roster,get,query}`.
    #[serde(default)]
    pub timeline: bool,
    /// Permit namespace-isolated `slot.{list,put,delete}` (`ext:<id>:*`) prompt slot operations.
    #[serde(default)]
    pub prompt: bool,
    /// Permit controlled `inference.generate` calls via kernel `Oracle` (`utility_model`).
    #[serde(default)]
    pub inference: bool,
    /// Permit namespace-isolated `secret.{get,set,delete,list_keys}` host `0600` vault operations.
    #[serde(default)]
    pub secrets: bool,
}

impl SyscallAccess {
    /// Zero Syscall permissions.
    pub const NONE: Self = Self {
        storage: false,
        timeline: false,
        prompt: false,
        inference: false,
        secrets: false,
    };

    /// Full Syscall permissions across all five host service families.
    pub const FULL: Self = Self {
        storage: true,
        timeline: true,
        prompt: true,
        inference: true,
        secrets: true,
    };
}

/// Least-privilege permission boundary bound to an extension token.
///
/// Full operator and paired-device tokens omit this field (`None`), whereas host-supervised and
/// scoped remote extension tokens enforce strict Upcall registration whitelists, Syscall gates,
/// and `ext:<extension_id>:` namespace isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionPermissions {
    /// Canonical extension identifier enforcing `ext:<extension_id>:` namespace isolation.
    pub extension_id: String,
    /// Allowed Upcall registration slots.
    #[serde(default)]
    pub upcalls: UpcallAccess,
    /// Allowed host Syscall families.
    #[serde(default)]
    pub syscalls: SyscallAccess,
    /// Allowed synchronous hook boundary points when `upcalls.hook == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hook_points: Vec<HookPoint>,
    /// Allowed Control Plane namespaces when `upcalls.control == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_namespaces: Vec<String>,
}

impl ExtensionPermissions {
    /// Creates a minimal zero-permission boundary for `extension_id`.
    #[must_use]
    pub fn minimal(extension_id: impl Into<String>) -> Self {
        Self {
            extension_id: extension_id.into(),
            upcalls: UpcallAccess::NONE,
            syscalls: SyscallAccess::NONE,
            hook_points: Vec::new(),
            control_namespaces: Vec::new(),
        }
    }

    /// Canonical key/slot prefix enforced for this extension (`"ext:<extension_id>:"`).
    #[must_use]
    pub fn key_prefix(&self) -> String {
        format!("ext:{}:", self.extension_id)
    }

    /// Returns `true` when this extension is authorized to register hooks at `point`.
    #[must_use]
    pub fn allows_hook_point(&self, point: HookPoint) -> bool {
        self.upcalls.hook && self.hook_points.contains(&point)
    }

    /// Returns `true` when this extension is authorized to register Control Plane `namespace`.
    #[must_use]
    pub fn allows_control_namespace(&self, namespace: &str) -> bool {
        self.upcalls.control && self.control_namespaces.iter().any(|ns| ns == namespace)
    }
}

/// Request sent by an authenticated peer device to Control Plane `"pair.create"` to mint a
/// single-use pairing ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePairingRequest {
    /// Optional pinned `SourceId` (`None` = open peer ticket where the joining device identifies itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Plane permissions granted to the newly paired device (defaults to [`PlaneAccess::FULL`]).
    #[serde(default = "PlaneAccess::full")]
    pub planes: PlaneAccess,
    /// Optional time-to-live in seconds (`10..=86400`; defaults to `300`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional fallback human-readable label recorded on the ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional explicit endpoint list overriding the server profile's advertised endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<String>>,
}

impl CreatePairingRequest {
    /// Creates an open, full three-plane peer pairing request (recommended default for personal devices).
    #[must_use]
    pub const fn full_peer() -> Self {
        Self::full(None)
    }

    /// Creates a full three-plane pairing request with an optional pinned `SourceId`.
    #[must_use]
    pub const fn full(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::FULL,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }

    /// Creates a Data-Plane-only pairing request (ideal for restricted chat bridges).
    #[must_use]
    pub const fn data_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::DATA_ONLY,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }

    /// Creates a Control-Plane-only pairing request (scripts and monitoring dashboards).
    #[must_use]
    pub const fn control_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::CONTROL_ONLY,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }

    /// Creates an Extension-Plane-only pairing request (ideal for remote device nodes and extensions).
    #[must_use]
    pub const fn extension_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::EXTENSION_ONLY,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }
}

/// Non-secret metadata for an active unredeemed pairing ticket returned by `pair.list` / `pair.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTicketSummary {
    /// Unique identifier used to inspect or revoke this ticket prior to redemption.
    pub ticket_id: String,
    /// Optional pinned `SourceId` the joining device must receive (`None` = open peer ticket where
    /// the joining device identifies itself upon redemption).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Three-plane authorization mask granted upon redemption.
    pub planes: PlaneAccess,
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
    /// Optional human-readable device label persisted with the issued token metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    /// Optional client surface category (`"cli"`, `"desktop"`, `"ios"`, `"node"`) used to derive
    /// a natural `SourceId` (e.g. `"cli:erics-macbook"`) when redeeming an open peer ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    /// Optional explicit `SourceId` requested by the joining device (honored strictly on open
    /// tickets where `ticket.source_id.is_none()`; ignored on pinned tickets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
}

impl fmt::Debug for PairingRedeemRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingRedeemRequest")
            .field("code", &"[REDACTED]")
            .field("client_nonce", &self.client_nonce)
            .field("device_label", &self.device_label)
            .field("device_kind", &self.device_kind)
            .field("source_id", &self.source_id)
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
    /// Human-readable device label persisted with this token in `TokenStore`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Three-plane authorization mask granted to the issued token.
    pub planes: PlaneAccess,
    /// Verified identity snapshot including the live `proof` signing `client_nonce`.
    pub identity: IdentitySnapshot,
}

impl fmt::Debug for PairingRedeemResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingRedeemResponse")
            .field("token", &"[REDACTED]")
            .field("token_id", &self.token_id)
            .field("source_id", &self.source_id)
            .field("label", &self.label)
            .field("planes", &self.planes)
            .field("identity", &self.identity)
            .finish()
    }
}
