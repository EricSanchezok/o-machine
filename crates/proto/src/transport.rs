// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure zero-dependency transport URI parsing, relay validation, and live connection transport
//! classification shared across `proto`, `gateway`, `sdk`, `oms`, `om`, and `Homie`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Canonical URI scheme for Iroh QUIC P2P endpoints (`iroh://<64-hex-id>[?relay=...]`).
pub const IROH_SCHEME: &str = "iroh";

/// Canonical URI prefix for Iroh QUIC P2P endpoints.
pub const IROH_URI_PREFIX: &str = "iroh://";

/// Canonical ALPN negotiated on Iroh QUIC connections carrying O-Machine HTTP/1.1 + WS planes.
pub const IROH_ALPN: &[u8] = b"o-machine/1";

/// Exact ASCII hexadecimal length of an Ed25519 Iroh `EndpointId` (32 bytes = 64 hex chars).
pub const IROH_ENDPOINT_ID_HEX_LEN: usize = 64;

/// Maximum number of `relay=` hint URLs permitted in a single `iroh://` endpoint URI or config.
pub const MAX_IROH_RELAY_URLS: usize = 4;

/// Maximum UTF-8 byte length of a single normalized Iroh relay URL.
pub const MAX_IROH_RELAY_URL_BYTES: usize = 256;

/// Validation error returned when parsing or constructing an [`IrohEndpointUri`] or relay URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportUriError {
    /// URI does not begin with `iroh://`.
    InvalidScheme(String),
    /// Endpoint ID is not 64 ASCII hexadecimal characters.
    InvalidEndpointId(String),
    /// URI contains a forbidden path, fragment, userinfo, or unknown query parameter.
    InvalidStructure(String),
    /// One of the relay URLs is malformed, insecure, or exceeds bounds.
    InvalidRelayUrl(String),
    /// Too many relay URLs were supplied.
    TooManyRelays(usize),
}

impl fmt::Display for TransportUriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScheme(msg) => write!(f, "invalid transport URI scheme: {msg}"),
            Self::InvalidEndpointId(msg) => write!(f, "invalid Iroh endpoint ID: {msg}"),
            Self::InvalidStructure(msg) => write!(f, "invalid Iroh endpoint URI: {msg}"),
            Self::InvalidRelayUrl(msg) => write!(f, "invalid Iroh relay URL: {msg}"),
            Self::TooManyRelays(count) => write!(
                f,
                "too many Iroh relay URLs ({count}); maximum is {MAX_IROH_RELAY_URLS}"
            ),
        }
    }
}

impl std::error::Error for TransportUriError {}

/// Relay discovery strategy for Iroh QUIC endpoints.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IrohRelayMode {
    /// Use upstream n0 default global relay servers.
    #[default]
    Default,
    /// Use strictly the operator-configured `relay_urls` (recommended for regional/private relays).
    Custom,
    /// Disable relay servers entirely (LAN / direct UDP hole-punching only).
    Disabled,
}

impl IrohRelayMode {
    /// Checks local relay configuration. Peer hints in endpoint URIs are independent.
    pub fn normalize_urls(self, urls: &[String]) -> Result<Vec<String>, TransportUriError> {
        match (self, urls.is_empty()) {
            (Self::Custom, true) => {
                return Err(TransportUriError::InvalidRelayUrl(
                    "custom mode requires at least one relay URL".to_owned(),
                ));
            }
            (Self::Default | Self::Disabled, false) => {
                return Err(TransportUriError::InvalidRelayUrl(
                    "set relay mode to custom to configure relay URLs".to_owned(),
                ));
            }
            _ => {}
        }
        if urls.len() > MAX_IROH_RELAY_URLS {
            return Err(TransportUriError::TooManyRelays(urls.len()));
        }
        let mut normalized = Vec::with_capacity(urls.len());
        for url in urls {
            let relay = validate_iroh_relay_url(url)?;
            if normalized.contains(&relay) {
                return Err(TransportUriError::InvalidRelayUrl(format!(
                    "duplicate relay URL '{relay}'"
                )));
            }
            normalized.push(relay);
        }
        Ok(normalized)
    }

    /// Returns the canonical snake-case string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Custom => "custom",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for IrohRelayMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for IrohRelayMode {
    type Err = TransportUriError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "custom" => Ok(Self::Custom),
            "disabled" => Ok(Self::Disabled),
            other => Err(TransportUriError::InvalidStructure(format!(
                "unsupported iroh relay_mode '{other}' (expected 'default', 'custom', or 'disabled')"
            ))),
        }
    }
}

/// Static transport family derived solely from an endpoint URI string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointTransport {
    /// Standard TLS-encrypted HTTPS/WSS endpoint.
    DirectHttps,
    /// Plaintext HTTP/WS endpoint (loopback or explicit opt-in LAN).
    DirectHttp,
    /// End-to-end encrypted Iroh QUIC endpoint (`iroh://`).
    Iroh,
}

/// Live runtime transport path observed for the active client-to-server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionTransport {
    /// Direct HTTPS/WSS connection to a public or reverse-proxied server.
    DirectHttps,
    /// Direct HTTP/WS connection (loopback or LAN).
    DirectHttp,
    /// Direct peer-to-peer Iroh QUIC connection (hole-punched or LAN direct).
    IrohDirect,
    /// End-to-end encrypted Iroh QUIC connection tunneled through a stateless relay.
    IrohRelayed,
}

impl ConnectionTransport {
    /// Returns the canonical snake-case string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectHttps => "direct_https",
            Self::DirectHttp => "direct_http",
            Self::IrohDirect => "iroh_direct",
            Self::IrohRelayed => "iroh_relayed",
        }
    }

    /// Returns a concise human-readable transport posture label for CLI and diagnostics.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::DirectHttps => "Direct HTTPS",
            Self::DirectHttp => "Direct HTTP",
            Self::IrohDirect => "P2P Direct (Iroh)",
            Self::IrohRelayed => "Encrypted Relay (Iroh)",
        }
    }
}

impl fmt::Display for ConnectionTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

/// Validated, canonicalized Iroh endpoint URI (`iroh://<64-hex-id>[?relay=<url>...]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrohEndpointUri {
    /// Canonical lowercase 64-hex Ed25519 Iroh `EndpointId`.
    pub endpoint_id: String,
    /// Ordered, deduplicated relay hint URLs embedded in the URI query string.
    pub relay_urls: Vec<String>,
}

impl IrohEndpointUri {
    /// Validates and constructs a canonical [`IrohEndpointUri`] from parts.
    pub fn new(
        endpoint_id: &str,
        relay_urls: impl IntoIterator<Item = String>,
    ) -> Result<Self, TransportUriError> {
        let normalized_id = normalize_iroh_endpoint_id(endpoint_id)?;
        let mut deduped = Vec::new();
        for raw_relay in relay_urls {
            let normalized = validate_iroh_relay_url(&raw_relay)?;
            if !deduped.iter().any(|existing| existing == &normalized) {
                deduped.push(normalized);
            }
            if deduped.len() > MAX_IROH_RELAY_URLS {
                return Err(TransportUriError::TooManyRelays(deduped.len()));
            }
        }
        Ok(Self {
            endpoint_id: normalized_id,
            relay_urls: deduped,
        })
    }

    /// Parses and validates an `iroh://<endpoint_id>[?relay=<url>...]` URI string.
    pub fn parse(raw: &str) -> Result<Self, TransportUriError> {
        let trimmed = raw.trim();
        let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
            return Err(TransportUriError::InvalidScheme(format!(
                "expected '{IROH_URI_PREFIX}' prefix (got '{raw}')"
            )));
        };
        if !scheme.eq_ignore_ascii_case(IROH_SCHEME) {
            return Err(TransportUriError::InvalidScheme(format!(
                "expected '{IROH_SCHEME}' scheme (got '{scheme}')"
            )));
        }
        if after_scheme.contains('#')
            || after_scheme.contains('\\')
            || after_scheme
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(TransportUriError::InvalidStructure(
                "must not contain fragments, backslashes, whitespace, or control characters"
                    .to_owned(),
            ));
        }

        let (authority, query_opt) = match after_scheme.split_once('?') {
            Some((auth, query)) => (auth, Some(query)),
            None => (after_scheme, None),
        };
        let authority = authority.trim_end_matches('/');
        if authority.contains('/') || authority.contains('@') || authority.contains(':') {
            return Err(TransportUriError::InvalidStructure(
                "authority must be a bare 64-hex endpoint ID without userinfo, port, or path"
                    .to_owned(),
            ));
        }
        let endpoint_id = normalize_iroh_endpoint_id(authority)?;

        let mut relay_urls = Vec::new();
        if let Some(query) = query_opt {
            if query.is_empty() {
                return Err(TransportUriError::InvalidStructure(
                    "empty query string is not allowed".to_owned(),
                ));
            }
            for pair in query.split('&') {
                let Some((key, val)) = pair.split_once('=') else {
                    return Err(TransportUriError::InvalidStructure(format!(
                        "malformed query parameter '{pair}'"
                    )));
                };
                if key != "relay" {
                    return Err(TransportUriError::InvalidStructure(format!(
                        "unsupported query parameter '{key}' (only 'relay' is permitted)"
                    )));
                }
                let decoded = percent_decode_query_value(val)?;
                let normalized_relay = validate_iroh_relay_url(&decoded)?;
                if !relay_urls
                    .iter()
                    .any(|existing| existing == &normalized_relay)
                {
                    relay_urls.push(normalized_relay);
                }
                if relay_urls.len() > MAX_IROH_RELAY_URLS {
                    return Err(TransportUriError::TooManyRelays(relay_urls.len()));
                }
            }
        }

        Ok(Self {
            endpoint_id,
            relay_urls,
        })
    }

    /// Formats this endpoint URI in canonical, QR-compact RFC 3986 form.
    #[must_use]
    pub fn to_canonical_string(&self) -> String {
        if self.relay_urls.is_empty() {
            return format!("{IROH_URI_PREFIX}{}", self.endpoint_id);
        }
        let mut out = format!("{IROH_URI_PREFIX}{}?", self.endpoint_id);
        for (idx, relay) in self.relay_urls.iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            out.push_str("relay=");
            out.push_str(&encode_relay_query_value(relay));
        }
        out
    }
}

impl fmt::Display for IrohEndpointUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// Returns `true` when `raw` begins with the `iroh://` scheme (ASCII case-insensitive).
#[must_use]
pub fn is_iroh_endpoint(raw: &str) -> bool {
    raw.trim()
        .get(..IROH_URI_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(IROH_URI_PREFIX))
}

/// Classifies an endpoint URI string into its static [`EndpointTransport`] family.
#[must_use]
pub fn classify_endpoint_transport(raw: &str) -> Option<EndpointTransport> {
    let trimmed = raw.trim();
    let (scheme, _) = trimmed.split_once("://")?;
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") {
        Some(EndpointTransport::DirectHttps)
    } else if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("ws") {
        Some(EndpointTransport::DirectHttp)
    } else if scheme.eq_ignore_ascii_case(IROH_SCHEME) {
        Some(EndpointTransport::Iroh)
    } else {
        None
    }
}

/// Validates and normalizes an Iroh relay URL (`https://...`, or loopback `http://...` for local tests).
pub fn validate_iroh_relay_url(raw: &str) -> Result<String, TransportUriError> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed.len() > MAX_IROH_RELAY_URL_BYTES {
        return Err(TransportUriError::InvalidRelayUrl(format!(
            "relay URL must be 1..={MAX_IROH_RELAY_URL_BYTES} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(TransportUriError::InvalidRelayUrl(
            "relay URL must not contain whitespace or control characters".to_owned(),
        ));
    }
    let Some((raw_scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err(TransportUriError::InvalidRelayUrl(format!(
            "relay URL '{raw}' must include 'https://' scheme"
        )));
    };
    let is_https = raw_scheme.eq_ignore_ascii_case("https");
    let is_http = raw_scheme.eq_ignore_ascii_case("http");
    if !is_https && !is_http {
        return Err(TransportUriError::InvalidRelayUrl(format!(
            "relay URL '{raw}' must use 'https://' (got '{raw_scheme}://')"
        )));
    }

    let auth_end = after_scheme
        .find(['/', '?', '#', '\\'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    let rest = &after_scheme[auth_end..];
    if authority.is_empty()
        || authority.contains('@')
        || !rest.is_empty()
        || !is_valid_relay_authority(authority)
    {
        return Err(TransportUriError::InvalidRelayUrl(format!(
            "relay URL '{raw}' has an invalid host, port, or forbidden path, query or fragment"
        )));
    }
    if is_http && !is_loopback_authority(authority) {
        return Err(TransportUriError::InvalidRelayUrl(format!(
            "relay URL '{raw}' must use 'https://' for non-loopback hosts"
        )));
    }
    let scheme = if is_https { "https" } else { "http" };
    Ok(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

fn normalize_iroh_endpoint_id(raw: &str) -> Result<String, TransportUriError> {
    let trimmed = raw.trim();
    if trimmed.len() != IROH_ENDPOINT_ID_HEX_LEN || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(TransportUriError::InvalidEndpointId(format!(
            "expected {IROH_ENDPOINT_ID_HEX_LEN} hexadecimal characters (got '{trimmed}')"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn is_valid_relay_authority(host_port: &str) -> bool {
    if host_port.is_empty() {
        return false;
    }
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((addr, after_bracket)) = bracketed.split_once(']') else {
            return false;
        };
        if addr.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        return after_bracket.is_empty()
            || after_bracket
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    }
    match host_port.split_once(':') {
        Some((host, port)) => {
            !host.is_empty()
                && !port.is_empty()
                && !port.contains(':')
                && port.parse::<u16>().is_ok()
        }
        None => true,
    }
}

fn is_loopback_authority(host_port: &str) -> bool {
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((addr, _)) = bracketed.split_once(']') else {
            return false;
        };
        return addr
            .parse::<Ipv6Addr>()
            .is_ok_and(|v6| IpAddr::V6(v6).to_canonical().is_loopback());
    }
    let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
    if host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case("localhost.") {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|v4| v4.is_loopback())
}

fn encode_relay_query_value(relay: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(relay.len());
    for byte in relay.bytes() {
        // RFC 3986 query value safe subset: preserve `:` `/` `[` `]` unencoded for QR compactness
        // and human readability while escaping `&` `=` `%` `#` and non-ASCII/control bytes.
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':' | b'/' | b'[' | b']')
        {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

fn percent_decode_query_value(raw: &str) -> Result<String, TransportUriError> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            if idx + 2 >= bytes.len() {
                return Err(TransportUriError::InvalidRelayUrl(format!(
                    "truncated percent-escape in relay value '{raw}'"
                )));
            }
            let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
            else {
                return Err(TransportUriError::InvalidRelayUrl(format!(
                    "invalid percent-escape in relay value '{raw}'"
                )));
            };
            decoded.push((hi << 4) | lo);
            idx += 3;
            continue;
        }
        decoded.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8(decoded).map_err(|_| {
        TransportUriError::InvalidRelayUrl(format!("relay value '{raw}' is not valid UTF-8"))
    })
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
