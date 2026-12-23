// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared HTTP/WebSocket route paths, subprotocol negotiation, bearer-token extraction, and
//! RFC 9110 `Range` byte-range parsing used identically by server and client.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub use proto::wire::EXTENSION_PROTOCOL_VERSION;

use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};

/// Data Plane full-duplex WebSocket endpoint.
pub const PATH_DATA: &str = "/v1/data";
/// Control Plane structured JSON RPC endpoint (`POST`).
pub const PATH_CONTROL: &str = "/v1/control";
/// Control Plane raw binary blob upload/download endpoint (`POST` / `HEAD` / `GET /v1/blobs/{id}`).
pub const PATH_BLOBS: &str = "/v1/blobs";
/// Control Plane non-exclusive Signal Bus WebSocket endpoint (`GET`).
pub const PATH_SIGNAL: &str = "/v1/signal";
/// Extension Plane unified WebSocket endpoint for local extensions and remote device nodes.
pub const PATH_EXTENSION: &str = "/v1/extension";
/// Unauthenticated health & drain-aware probe endpoint (`GET`).
pub const PATH_HEALTHZ: &str = "/healthz";
/// Unauthenticated process liveness probe endpoint (`GET`, always `200 OK` while serving).
pub const PATH_LIVEZ: &str = "/livez";
/// Unauthenticated readiness probe endpoint (`GET`, `200 OK` iff initialized and not draining, else `503`).
pub const PATH_READYZ: &str = "/readyz";
/// Unauthenticated cryptographic identity & live challenge endpoint (`GET`).
pub const PATH_IDENTITY: &str = "/v1/identity";
/// Single-use pairing ticket redemption endpoint (`POST`).
pub const PATH_PAIR_REDEEM: &str = "/v1/pair/redeem";

/// The two negotiated still-image renditions. Originals retain the normal blob path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlobPreview {
    /// Compact grid and timeline image.
    Thumbnail,
    /// Fitted viewer image.
    Viewer,
}

impl BlobPreview {
    /// Longest decoded edge, in pixels.
    #[must_use]
    pub const fn max_edge(self) -> u32 {
        match self {
            Self::Thumbnail => 384,
            Self::Viewer => 1280,
        }
    }

    /// Upper bound on encoded response bytes before allocation.
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Thumbnail => 640 * 1024,
            Self::Viewer => 6 * 1024 * 1024,
        }
    }

    /// Parse a case-sensitive path component from a preview request.
    #[must_use]
    pub fn from_path(value: &str) -> Option<Self> {
        [Self::Thumbnail, Self::Viewer]
            .into_iter()
            .find(|size| size.as_str() == value)
    }

    /// Versioned cache and path component.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Thumbnail => "thumbnail",
            Self::Viewer => "viewer",
        }
    }
}

/// Advertised on the authenticated original HEAD response.
pub const HEADER_BLOB_PREVIEW_VERSION: &str = "x-blob-previews";
/// Original name for the preview capability version header.
pub use HEADER_BLOB_PREVIEW_VERSION as HEADER_BLOB_PREVIEWS;
/// Original address bound to a derivative.
pub const HEADER_BLOB_SOURCE: &str = "x-blob-source";
/// Size class bound to the derivative.
pub const HEADER_BLOB_PREVIEW_SIZE: &str = "x-blob-preview";
/// Original name for the response size class header.
pub use HEADER_BLOB_PREVIEW_SIZE as HEADER_BLOB_PREVIEW;
/// Rendition encoding and size contract.
pub const BLOB_PREVIEW_VERSION: &str = "v1";

/// Default human-readable JSON WebSocket subprotocol identifier.
pub const SUBPROTOCOL_JSON: &str = "o-machine.v1";
/// Gzip-compressed binary JSON WebSocket subprotocol identifier.
pub const SUBPROTOCOL_GZIP: &str = "o-machine.v1.gzip";
/// Browser-compatible `Sec-WebSocket-Protocol` carrier prefix for bearer tokens.
///
/// Servers MUST extract the secret before upgrade and MUST NEVER echo any `bearer.*` token back
/// in the `101 Switching Protocols` response header.
pub const BEARER_SUBPROTOCOL_PREFIX: &str = "bearer.";

/// Optional filename header for raw binary blob upload/download.
pub const HEADER_BLOB_NAME: &str = "x-blob-name";
/// Response header indicating whether a blob is permanently pinned.
pub const HEADER_BLOB_PINNED: &str = "x-blob-pinned";
/// Response header advertising the server's immutable [`proto::MachineId`] on every HTTP and WS
/// `101` response once identity is initialized.
pub const HEADER_MACHINE_ID: &str = "x-o-machine-id";
/// Response header advertising the monotonically increasing version number of the server's active
/// [`proto::identity::SignedIdentityProfile`] as a zero-RTT cache-invalidation hint.
pub const HEADER_PROFILE_VERSION: &str = "x-o-machine-profile-version";
/// Comma-separated supported v1 presentation formats on Data, Signal and Control requests.
pub const HEADER_PRESENTATION_FORMATS: &str = "x-o-machine-presentation-v1";

/// Parsed result of inspecting client `Sec-WebSocket-Protocol` offer headers.
#[derive(Clone, PartialEq, Eq)]
pub struct WsProtocolOffer {
    /// Negotiated wire codec (defaults to [`CodecKind::Json`] when omitted).
    pub codec: CodecKind,
    /// Subprotocol token to echo in the `101` response (`None` if client offered no codec token;
    /// NEVER contains a `bearer.*` secret).
    pub echo_subprotocol: Option<&'static str>,
    /// Optional bearer token extracted from a `bearer.<token>` subprotocol entry.
    pub bearer_token: Option<String>,
}

impl std::fmt::Debug for WsProtocolOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsProtocolOffer")
            .field("codec", &self.codec)
            .field("echo_subprotocol", &self.echo_subprotocol)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Extracts a bearer token from an HTTP `Authorization: Bearer <token>` header value.
pub fn parse_bearer_authorization(header_val: &str) -> Option<String> {
    let trimmed = header_val.trim();
    let (scheme, secret) = trimmed.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = secret.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// Parses one or more `Sec-WebSocket-Protocol` header values into a safe [`WsProtocolOffer`].
///
/// Honors client preference order across supported codec subprotocols while stripping any
/// `bearer.<token>` entry from `echo_subprotocol`. Rejects explicitly offered unknown non-bearer
/// subprotocols so version mismatches fail fast at handshake.
pub fn parse_ws_subprotocols<'a, I>(headers: I) -> Result<WsProtocolOffer>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut negotiated: Option<(CodecKind, &'static str)> = None;
    let mut bearer_token: Option<String> = None;
    let mut saw_unknown_codec = false;

    for raw in headers {
        for part in raw.split(',') {
            let item = part.trim();
            if item.is_empty() {
                continue;
            }
            if let Some(secret) = item.strip_prefix(BEARER_SUBPROTOCOL_PREFIX) {
                let cleaned = secret.trim();
                if !cleaned.is_empty() && bearer_token.is_none() {
                    bearer_token = Some(cleaned.to_owned());
                }
                continue;
            }
            if let Some(kind) = CodecKind::from_subprotocol(item) {
                if negotiated.is_none() {
                    negotiated = Some((kind, kind.subprotocol()));
                }
            } else {
                saw_unknown_codec = true;
            }
        }
    }

    if negotiated.is_none() && saw_unknown_codec {
        return Err(GatewayError::InvalidArgument(format!(
            "unsupported Sec-WebSocket-Protocol; expected '{SUBPROTOCOL_JSON}' or '{SUBPROTOCOL_GZIP}'"
        )));
    }

    let (codec, echo_subprotocol) = match negotiated {
        Some((kind, proto)) => (kind, Some(proto)),
        None => (CodecKind::Json, None),
    };
    Ok(WsProtocolOffer {
        codec,
        echo_subprotocol,
        bearer_token,
    })
}

/// Inclusive byte range `[start, end]` resolved against a blob's total byte length (RFC 9110 §14.1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// Zero-based inclusive start byte offset.
    pub start: u64,
    /// Zero-based inclusive end byte offset (`start <= end < total`).
    pub end: u64,
}

impl ByteRange {
    /// Parses a single-range `Range: bytes=<spec>` header against `total_bytes`.
    ///
    /// Supports `bytes=start-end`, open-ended `bytes=start-`, and suffix `bytes=-suffix`.
    /// Multi-range specs (`bytes=0-1, 4-5`) return `Err(InvalidArgument)`.
    pub fn parse(header: &str, total_bytes: u64) -> Result<Self> {
        Self::parse_with_open_end_limit(header, total_bytes, std::num::NonZeroU64::MAX)
    }

    /// Resolves one byte range, capping only an open end (bytes=start-) for streaming clients.
    pub fn parse_with_open_end_limit(
        header: &str,
        total_bytes: u64,
        limit: std::num::NonZeroU64,
    ) -> Result<Self> {
        let trimmed = header.trim();
        let spec = trimmed
            .split_once('=')
            .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
            .map(|(_, range)| range)
            .ok_or_else(|| {
                GatewayError::InvalidArgument(format!("unsupported Range unit '{trimmed}'"))
            })?
            .trim();

        if spec.contains(',') {
            return Err(GatewayError::InvalidArgument(
                "multiple byte ranges are not supported".to_owned(),
            ));
        }
        let (start_str, end_str) = spec.split_once('-').ok_or_else(|| {
            GatewayError::InvalidArgument(format!("malformed byte range '{trimmed}'"))
        })?;
        let start_str = start_str.trim();
        let end_str = end_str.trim();

        if total_bytes == 0 {
            return Err(GatewayError::RangeNotSatisfiable { total_bytes });
        }

        if start_str.is_empty() {
            // Suffix range: `bytes=-N` (last N bytes).
            let suffix: u64 = end_str.parse().map_err(|_| {
                GatewayError::InvalidArgument(format!("invalid suffix byte range '{trimmed}'"))
            })?;
            if suffix == 0 {
                return Err(GatewayError::RangeNotSatisfiable { total_bytes });
            }
            let start = total_bytes.saturating_sub(suffix);
            return Ok(Self {
                start,
                end: total_bytes - 1,
            });
        }

        let start: u64 = start_str.parse().map_err(|_| {
            GatewayError::InvalidArgument(format!("invalid range start '{trimmed}'"))
        })?;
        if start >= total_bytes {
            return Err(GatewayError::RangeNotSatisfiable { total_bytes });
        }

        let end = if end_str.is_empty() {
            start.saturating_add(limit.get() - 1).min(total_bytes - 1)
        } else {
            let parsed_end: u64 = end_str.parse().map_err(|_| {
                GatewayError::InvalidArgument(format!("invalid range end '{trimmed}'"))
            })?;
            if parsed_end < start {
                return Err(GatewayError::RangeNotSatisfiable { total_bytes });
            }
            parsed_end.min(total_bytes - 1)
        };

        Ok(Self { start, end })
    }

    /// Exact number of bytes covered by `[start, end]` inclusive.
    #[inline]
    pub const fn len(self) -> u64 {
        (self.end - self.start) + 1
    }

    /// Returns `true` when this range contains zero bytes (always `false` for validated ranges).
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len() == 0
    }
}

/// Maximum UTF-8 byte length preserved for optional blob filenames (`x-blob-name` / `?name=`).
pub const MAX_BLOB_NAME_BYTES: usize = 255;

/// Normalizes an optional blob filename for safe HTTP header transmission and RFC 6266 §4.3
/// attachment downloads: keeps only the final path segment (stripping `/` and `\`), strips
/// CR/LF/control characters, rejects `.` and `..`, and truncates on a UTF-8 boundary to
/// [`MAX_BLOB_NAME_BYTES`].
#[must_use]
pub fn sanitize_header_filename(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '\r' && *ch != '\n')
        .collect();
    let basename = cleaned
        .rsplit(['/', '\\'])
        .map(str::trim)
        .find(|seg| !seg.is_empty())?;
    if matches!(basename, "." | "..") {
        return None;
    }
    let truncated = truncate_utf8_bytes(basename, MAX_BLOB_NAME_BYTES).trim();
    if truncated.is_empty() || matches!(truncated, "." | "..") {
        return None;
    }
    Some(truncated.to_owned())
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Percent-encodes a UTF-8 string using RFC 3986 unreserved characters (`A-Z a-z 0-9 - _ . ~`),
/// yielding a strictly visible-ASCII string safe for URL query parameters and HTTP headers.
#[must_use]
pub fn percent_encode_utf8(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

/// Decodes a percent-encoded UTF-8 string back into its original text.
///
/// Unencoded plain strings pass through unchanged, and malformed `%` sequences or invalid UTF-8
/// byte runs fall back lossily without panicking.
#[must_use]
pub fn percent_decode_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
        {
            decoded.push((hi << 4) | lo);
            idx += 3;
            continue;
        }
        decoded.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8(decoded)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Formats an HTTP `Content-Disposition: attachment` header value that is guaranteed to be valid
/// visible ASCII while preserving full UTF-8 filenames via RFC 5987 (`filename*=UTF-8''...`).
#[must_use]
pub fn format_attachment_content_disposition(raw_name: &str) -> String {
    let Some(sanitized) = sanitize_header_filename(raw_name) else {
        return "attachment".to_owned();
    };
    let is_plain_ascii = sanitized
        .bytes()
        .all(|b| (0x20..=0x7E).contains(&b) && !matches!(b, b'"' | b'\\' | b';' | b'/'));
    if is_plain_ascii {
        return format!("attachment; filename=\"{sanitized}\"");
    }

    let ascii_fallback: String = sanitized
        .chars()
        .filter(|ch| ch.is_ascii_graphic() && !matches!(ch, '"' | '\\' | ';' | '/'))
        .collect();
    let fallback = if ascii_fallback.is_empty()
        || matches!(ascii_fallback.as_str(), "." | "..")
        || ascii_fallback.starts_with("..")
    {
        "download".to_owned()
    } else if ascii_fallback.starts_with('.') {
        format!("download{ascii_fallback}")
    } else {
        ascii_fallback
    };
    let encoded = percent_encode_utf8(&sanitized);
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// Parses an endpoint URL's scheme (`http`/`https`/`ws`/`wss`, case-insensitive) and validates its
/// RFC 3986 authority (`[userinfo@]host[:port]`) without external URL crates.
fn parse_endpoint_parts(raw: &str) -> Option<(&'static str, &str, &str)> {
    let trimmed = raw.trim();
    let (raw_scheme, after_scheme) = trimmed.split_once("://")?;
    let canonical_scheme = if raw_scheme.eq_ignore_ascii_case("http")
        || raw_scheme.eq_ignore_ascii_case("ws")
    {
        "http"
    } else if raw_scheme.eq_ignore_ascii_case("https") || raw_scheme.eq_ignore_ascii_case("wss") {
        "https"
    } else {
        return None;
    };

    let auth_end = after_scheme
        .find(['/', '?', '#', '\\'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    let rest = &after_scheme[auth_end..];
    if authority.is_empty()
        || authority.contains('@')
        || rest.starts_with('\\')
        || rest.contains(['?', '#'])
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }

    if !is_valid_host_port(authority) {
        return None;
    }
    Some((canonical_scheme, authority, rest))
}

fn is_valid_host_port(host_port: &str) -> bool {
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

/// Validates a base URL for HTTP services that cannot dial Gateway transports or `WebSockets`.
pub fn normalize_http_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if !trimmed.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(GatewayError::InvalidArgument(
            "base_url must be an http:// or https:// URL without whitespace".to_owned(),
        ));
    }
    normalize_direct_endpoint_url(trimmed)
}

/// Normalizes an HTTP/HTTPS/WS/WSS or `iroh://` base URL into its canonical endpoint form.
pub fn normalize_endpoint_url(raw: &str) -> Result<String> {
    if proto::is_iroh_endpoint(raw) {
        let parsed = proto::IrohEndpointUri::parse(raw)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        return Ok(parsed.to_canonical_string());
    }
    normalize_direct_endpoint_url(raw)
}

/// Normalizes operator-managed HTTP(S) addresses, including historical WS(S) aliases.
/// Host-managed transport addresses are supplied by the listener separately.
pub fn normalize_direct_endpoint_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let Some((scheme, authority, rest)) = parse_endpoint_parts(trimmed) else {
        return Err(GatewayError::InvalidArgument(format!(
            "base_url must be a valid http://, https://, ws:// or wss:// endpoint (got '{raw}')"
        )));
    };
    Ok(format!("{scheme}://{authority}{rest}"))
}

/// Returns `true` when `http_base_url` strictly targets the local loopback interface (`localhost`,
/// `127.0.0.0/8`, `[::1]`, or IPv4-mapped `[::ffff:127.0.0.0/8]`), allowing clients to bypass OS
/// HTTP/SOCKS proxies and permit local plaintext HTTP cleanly without matching spoofed hostnames
/// such as `127.0.0.1.evil.com` or `[::1]evil.com`.
pub fn is_loopback_endpoint(http_base_url: &str) -> bool {
    let Some((_, authority, _)) = parse_endpoint_parts(http_base_url) else {
        return false;
    };
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((addr, after_bracket)) = bracketed.split_once(']') else {
            return false;
        };
        let port_ok = after_bracket.is_empty()
            || after_bracket
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
        if !port_ok {
            return false;
        }
        return addr
            .parse::<Ipv6Addr>()
            .is_ok_and(|v6| IpAddr::V6(v6).to_canonical().is_loopback());
    }
    let host = match host_port.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || port.contains(':') || port.parse::<u16>().is_err() {
                return false;
            }
            h
        }
        None => host_port,
    };
    if host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case("localhost.") {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|v4| v4.is_loopback())
}

/// Returns `true` when `url` uses encrypted `https://`/`wss://`/`iroh://` transport OR targets a
/// local loopback interface (`localhost`, `127.0.0.0/8`, `[::1]`).
#[must_use]
pub fn is_secure_or_loopback_endpoint(url: &str) -> bool {
    if proto::is_iroh_endpoint(url) {
        return proto::IrohEndpointUri::parse(url).is_ok();
    }
    let Some((scheme, _, _)) = parse_endpoint_parts(url) else {
        return false;
    };
    scheme == "https" || is_loopback_endpoint(url)
}

/// Zero-dependency IPv4/IPv6 CIDR network block used for `server.trusted_proxies` matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IpNet {
    /// IPv4 network (`addr` masked to `prefix` high bits, `0..=32`).
    V4 {
        /// Masked network address in host byte order.
        network: u32,
        /// Subnet bitmask in host byte order.
        mask: u32,
        /// CIDR prefix length (`0..=32`).
        prefix: u8,
    },
    /// IPv6 network (`addr` masked to `prefix` high bits, `0..=128`).
    V6 {
        /// Masked network address in host byte order.
        network: u128,
        /// Subnet bitmask in host byte order.
        mask: u128,
        /// CIDR prefix length (`0..=128`).
        prefix: u8,
    },
}

impl IpNet {
    /// Returns `true` when `ip` (canonicalized so IPv4-mapped IPv6 matches IPv4) belongs to this CIDR.
    #[inline]
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self, ip.to_canonical()) {
            (
                Self::V4 {
                    network,
                    mask,
                    prefix: _,
                },
                IpAddr::V4(v4),
            ) => (u32::from(v4) & *mask) == *network,
            (
                Self::V6 {
                    network,
                    mask,
                    prefix: _,
                },
                IpAddr::V6(v6),
            ) => (u128::from(v6) & *mask) == *network,
            _ => false,
        }
    }
}

impl fmt::Display for IpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::V4 {
                network, prefix, ..
            } => write!(f, "{}/{prefix}", Ipv4Addr::from(network)),
            Self::V6 {
                network, prefix, ..
            } => write!(f, "{}/{prefix}", Ipv6Addr::from(network)),
        }
    }
}

/// Parses a single IP address (`"127.0.0.1"`, `"::1"`) or CIDR block (`"10.0.0.0/8"`, `"fc00::/7"`)
/// into a canonical [`IpNet`].
pub fn parse_ip_net(raw: &str) -> Result<IpNet> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GatewayError::InvalidArgument(
            "trusted proxy IP/CIDR entry must not be empty".to_owned(),
        ));
    }
    let (ip_str, prefix_opt) = match trimmed.split_once('/') {
        Some((ip_part, prefix_part)) => (ip_part.trim(), Some(prefix_part.trim())),
        None => (trimmed, None),
    };
    let parsed_ip: IpAddr = ip_str.parse().map_err(|err| {
        GatewayError::InvalidArgument(format!("invalid IP address '{ip_str}' in '{raw}': {err}"))
    })?;
    let canonical = parsed_ip.to_canonical();
    match canonical {
        IpAddr::V4(v4) => {
            let prefix: u8 = match prefix_opt {
                Some(p) => {
                    let parsed = p.parse::<u8>().map_err(|err| {
                        GatewayError::InvalidArgument(format!(
                            "invalid IPv4 CIDR prefix '{p}' in '{raw}': {err}"
                        ))
                    })?;
                    // IPv4-mapped IPv6 CIDRs (`::ffff:10.0.0.0/104`) must strictly specify `/96..=/128`.
                    if matches!(parsed_ip, IpAddr::V6(_)) {
                        if (96..=128).contains(&parsed) {
                            parsed - 96
                        } else {
                            return Err(GatewayError::InvalidArgument(format!(
                                "IPv4-mapped IPv6 CIDR prefix '{p}' in '{raw}' must be 96..=128"
                            )));
                        }
                    } else if parsed <= 32 {
                        parsed
                    } else {
                        return Err(GatewayError::InvalidArgument(format!(
                            "IPv4 CIDR prefix '{p}' in '{raw}' must be 0..=32"
                        )));
                    }
                }
                None => 32,
            };
            let mask = if prefix == 0 {
                0
            } else {
                !0_u32 << (32 - prefix)
            };
            Ok(IpNet::V4 {
                network: u32::from(v4) & mask,
                mask,
                prefix,
            })
        }
        IpAddr::V6(v6) => {
            let prefix: u8 = match prefix_opt {
                Some(p) => {
                    let parsed = p.parse::<u8>().map_err(|err| {
                        GatewayError::InvalidArgument(format!(
                            "invalid IPv6 CIDR prefix '{p}' in '{raw}': {err}"
                        ))
                    })?;
                    if parsed > 128 {
                        return Err(GatewayError::InvalidArgument(format!(
                            "IPv6 CIDR prefix '{p}' in '{raw}' must be 0..=128"
                        )));
                    }
                    parsed
                }
                None => 128,
            };
            let mask = if prefix == 0 {
                0
            } else {
                !0_u128 << (128 - prefix)
            };
            Ok(IpNet::V6 {
                network: u128::from(v6) & mask,
                mask,
                prefix,
            })
        }
    }
}

/// Resolves the authoritative client [`IpAddr`] from TCP `peer_ip` and raw `X-Forwarded-For`
/// header byte slices using `trusted_proxies`.
///
/// - When `peer_ip` is NOT inside `trusted_proxies`, all forwarding headers are ignored outright.
/// - When `peer_ip` IS inside `trusted_proxies`, walks raw header bytes right-to-left splitting on
///   `b','` so an attacker-injected non-UTF-8 (`obs-text`) prefix can never cause the proxy-appended
///   rightmost hops to be dropped via `HeaderValue::to_str()`.
/// - Accepts plain IPv4/IPv6, `ip:port` / `[ipv6]:port`, and bracketed `[ipv6]` proxy hops.
#[must_use]
pub fn resolve_client_ip_from_xff_bytes(
    peer_ip: IpAddr,
    xff_headers: &[&[u8]],
    trusted_proxies: &[IpNet],
) -> IpAddr {
    let canonical_peer = peer_ip.to_canonical();
    if trusted_proxies.is_empty()
        || !trusted_proxies
            .iter()
            .any(|net| net.contains(canonical_peer))
    {
        return canonical_peer;
    }

    let mut fallback = canonical_peer;
    for header in xff_headers.iter().rev() {
        for raw_hop in header.rsplit(|b| *b == b',') {
            let trimmed = trim_ascii_ws(raw_hop);
            if trimmed.is_empty() {
                continue;
            }
            let Ok(hop_str) = std::str::from_utf8(trimmed) else {
                return fallback;
            };
            let Some(hop_ip) = parse_xff_hop_ip(hop_str) else {
                return fallback;
            };
            let canonical = hop_ip.to_canonical();
            if !trusted_proxies.iter().any(|net| net.contains(canonical)) {
                return canonical;
            }
            fallback = canonical;
        }
    }
    fallback
}

/// Resolves the authoritative client [`IpAddr`] from TCP `peer_ip` and UTF-8 `X-Forwarded-For`
/// header values using `trusted_proxies`.
#[must_use]
pub fn resolve_client_ip_from_xff(
    peer_ip: IpAddr,
    xff_values: &[&str],
    trusted_proxies: &[IpNet],
) -> IpAddr {
    let byte_slices: Vec<&[u8]> = xff_values.iter().map(|s| s.as_bytes()).collect();
    resolve_client_ip_from_xff_bytes(peer_ip, &byte_slices, trusted_proxies)
}

fn trim_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b' ' || first == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last == b' ' || last == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn parse_xff_hop_ip(raw: &str) -> Option<IpAddr> {
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sa) = raw.parse::<SocketAddr>() {
        return Some(sa.ip());
    }
    if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Ok(v6) = inner.parse::<Ipv6Addr>()
    {
        return Some(IpAddr::V6(v6));
    }
    None
}

/// Converts an HTTP(S), WS(S), or `iroh://` base URL plus path suffix into a WebSocket upgrade URL.
///
/// For `iroh://` endpoints, emits a synthetic `ws://iroh.invalid{path_and_query}` URL used solely
/// to construct the RFC 6455 HTTP/1.1 Upgrade request transmitted over the already-encrypted QUIC
/// stream.
pub fn build_ws_url(base_url: &str, path_and_query: &str) -> Result<String> {
    if proto::is_iroh_endpoint(base_url) {
        let _ = proto::IrohEndpointUri::parse(base_url)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        return Ok(format!("ws://iroh.invalid{path_and_query}"));
    }
    let http_base = normalize_endpoint_url(base_url)?;
    let ws_base = if let Some(rest) = http_base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return Err(GatewayError::InvalidArgument(format!(
            "cannot convert base_url '{base_url}' to ws/wss"
        )));
    };
    Ok(format!("{ws_base}{path_and_query}"))
}
