// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compact QR-encodable single-use pairing ticket codec (`om://p/<base64url>`) and Control Plane
//! pairing request/response contracts.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::id::{MachineId, SourceId};
use crate::identity::IdentitySnapshot;
use crate::permissions::{ExtensionPermissions, PlaneAccess};
use crate::transport::{
    EndpointTransport, IrohEndpointUri, classify_endpoint_transport, is_iroh_endpoint,
};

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
    /// Projects the same single-use code and expiry onto direct endpoints for clients
    /// that reject unknown schemes. Returns `None` if no direct route was advertised.
    #[must_use]
    pub fn direct_only(&self) -> Option<Self> {
        let mut ticket = self.clone();
        ticket.endpoints.retain(|endpoint| {
            matches!(
                classify_endpoint_transport(endpoint),
                Some(EndpointTransport::DirectHttp | EndpointTransport::DirectHttps)
            )
        });
        (!ticket.endpoints.is_empty()).then_some(ticket)
    }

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

/// Prepares lossless v1 pairing candidates before an issuer creates any durable state.
/// An oversized Iroh URI can be represented by several candidates for the same key,
/// each carrying a relay hint. Lengths include query escaping and v1 scheme compression.
pub fn prepare_pairing_endpoints(endpoints: &[String]) -> Result<Vec<String>, PairingUriError> {
    let mut candidates = Vec::new();
    for endpoint in endpoints {
        if is_iroh_endpoint(endpoint) && endpoint.len() > usize::from(u8::MAX) {
            let address = IrohEndpointUri::parse(endpoint)
                .map_err(|_| PairingUriError::InvalidTicket("invalid Iroh pairing endpoint"))?;
            if address.relay_urls.is_empty() {
                candidates.push(address.to_canonical_string());
            } else {
                for relay in address.relay_urls {
                    let candidate = IrohEndpointUri {
                        endpoint_id: address.endpoint_id.clone(),
                        relay_urls: vec![relay],
                    };
                    candidates.push(candidate.to_canonical_string());
                }
            }
        } else {
            candidates.push(endpoint.clone());
        }
        if candidates.len() > usize::from(u8::MAX) {
            return Err(PairingUriError::InvalidTicket("too many endpoints"));
        }
    }
    for candidate in &candidates {
        compact_endpoint_parts(candidate)?;
    }
    Ok(candidates)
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

fn compact_endpoint_parts(endpoint: &str) -> Result<(u8, u8, &str), PairingUriError> {
    let (tag, rest) = if let Some(rest) = endpoint.strip_prefix("http://") {
        (SCHEME_TAG_HTTP, rest)
    } else if let Some(rest) = endpoint.strip_prefix("https://") {
        (SCHEME_TAG_HTTPS, rest)
    } else {
        (SCHEME_TAG_RAW, endpoint)
    };
    let len = u8::try_from(rest.len())
        .map_err(|_| PairingUriError::InvalidTicket("pairing endpoint URL exceeds 255 bytes"))?;
    Ok((tag, len, rest))
}

fn encode_compact_endpoints(
    endpoints: &[String],
    buf: &mut Vec<u8>,
) -> Result<(), PairingUriError> {
    let count = u8::try_from(endpoints.len())
        .map_err(|_| PairingUriError::InvalidTicket("too many endpoints"))?;
    buf.push(count);
    for ep in endpoints {
        let (tag, len, rest) = compact_endpoint_parts(ep)?;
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
    /// Optional least-privilege extension permission scope bound to the paired token
    /// (required whenever `planes.extension == true` and `planes != PlaneAccess::FULL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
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
            extension: None,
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
            extension: None,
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
            extension: None,
        }
    }

    /// Creates a least-privilege scoped extension/node pairing request pinned authoritatively to
    /// `permissions.extension_id.source_id()` (`"ext:<id>"`) over [`PlaneAccess::EXTENSION`].
    #[must_use]
    pub fn extension(permissions: ExtensionPermissions) -> Self {
        Self {
            source_id: Some(permissions.extension_id.source_id()),
            planes: PlaneAccess::EXTENSION,
            ttl_secs: None,
            label: None,
            endpoints: None,
            extension: Some(permissions),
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
    /// Optional least-privilege extension permission scope granted upon redemption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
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
    /// Optional least-privilege extension permission scope bound to the issued token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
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
            .field("extension", &self.extension)
            .field("identity", &self.identity)
            .finish()
    }
}
