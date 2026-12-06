// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hardened server-side anti-SSRF streaming HTTPS bundle fetcher for `ext.install(Url)`.
//!
//! Security invariants:
//! - Enforces `https://` unless the target host is explicitly opted into
//!   `allow_private_registry_hosts` (enterprise mirrors / local integration tests).
//! - Resolves DNS via `tokio::net::lookup_host`, rejects any non-global IP (loopback, RFC 1918,
//!   link-local / cloud IMDS `169.254.169.254`, CGNAT, ULA, NAT64, multicast, unspecified) across
//!   **every** returned A/AAAA record, and pins the verified `SocketAddr`s into `reqwest`'s
//!   resolver to defeat DNS-rebinding TOCTOU.
//! - Handles HTTP redirects manually (max 5 hops), re-validating scheme, host allowlist, and DNS
//!   anti-SSRF on every hop.
//! - Streams bytes directly to a `0600` [`NamedTempFile`] enforcing `max_bytes` and verifying
//!   incremental SHA-256 against `expected_archive_sha256` before any tar extraction begins.

use std::fmt::Write as _;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use proto::is_valid_sha256_hex;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;
use url::Url;

use crate::error::{Result, ServerError};

const MAX_REDIRECT_HOPS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_MAX_REMOTE_BUNDLE_BYTES: u64 = 128 * 1024 * 1024;

/// Policy governing server-side remote `.tar.gz` bundle downloads (`ext.install(Url)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBundleFetchPolicy {
    /// Optional strict lowercase host allowlist (empty = allow any public HTTPS host).
    pub allowed_install_hosts: Vec<String>,
    /// Explicit lowercase host opt-in permitting private IPs and plaintext `http://`.
    pub allow_private_registry_hosts: Vec<String>,
    /// Hard byte ceiling enforced on both `Content-Length` and streamed response chunks.
    pub max_bytes: u64,
}

impl Default for RemoteBundleFetchPolicy {
    fn default() -> Self {
        Self {
            allowed_install_hosts: Vec::new(),
            allow_private_registry_hosts: Vec::new(),
            max_bytes: DEFAULT_MAX_REMOTE_BUNDLE_BYTES,
        }
    }
}

impl RemoteBundleFetchPolicy {
    fn is_private_host_allowed(&self, host_lower: &str) -> bool {
        self.allow_private_registry_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host_lower))
    }

    fn is_host_allowed(&self, host_lower: &str) -> bool {
        self.allowed_install_hosts.is_empty()
            || self
                .allowed_install_hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host_lower))
    }
}

/// Returns `true` when `ip` is a non-global address blocked by default anti-SSRF policy
/// (loopback, RFC 1918 private, link-local / cloud metadata `169.254.169.254`, CGNAT, ULA,
/// NAT64 well-known prefix, documentation, benchmark, broadcast, multicast, or unspecified).
#[must_use]
pub fn is_disallowed_remote_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ipv4(mapped);
            }
            is_disallowed_ipv6(v6)
        }
    }
}

const fn is_disallowed_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || a == 0 // 0.0.0.0/8 ("this network")
        || (a == 100 && (b & 0b1100_0000) == 64) // 100.64.0.0/10 (RFC 6598 CGNAT)
        || (a == 192 && b == 0 && (c == 0 || c == 2)) // 192.0.0.0/24, 192.0.2.0/24
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 (benchmarking)
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 (TEST-NET-2)
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 (TEST-NET-3)
        || a >= 240 // 240.0.0.0/4 (reserved)
}

const fn is_disallowed_ipv6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    let [b0, b1] = segs[1].to_be_bytes();
    let [b2, b3] = segs[2].to_be_bytes();
    let is_6to4_disallowed = segs[0] == 0x2002 && is_disallowed_ipv4(Ipv4Addr::new(b0, b1, b2, b3));
    v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 (Unique Local)
        || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 (Link-Local)
        || (segs[0] & 0xffc0) == 0xfec0 // fec0::/10 (Deprecated Site-Local)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0) // 100::/64 (RFC 6666 Discard)
        || (segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0) // ::/96 (Deprecated IPv4-compatible)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8) // 2001:db8::/32 (Documentation)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0) // 64:ff9b::/96 (NAT64 Well-Known)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001) // 64:ff9b:1::/48 (RFC 8215 Local-Use NAT64)
        || is_6to4_disallowed
}

struct ResolvedHop {
    url: Url,
    host: String,
    addrs: Vec<SocketAddr>,
}

/// Validates scheme, credentials, host allowlist, and DNS resolution for a single HTTP(S) hop.
async fn validate_and_resolve_hop(
    raw_url: &str,
    policy: &RemoteBundleFetchPolicy,
) -> Result<ResolvedHop> {
    let url = Url::parse(raw_url.trim()).map_err(|err| {
        ServerError::InvalidArgument(format!("invalid bundle url '{raw_url}': {err}"))
    })?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ServerError::InvalidArgument(
            "remote bundle url must not contain embedded userinfo credentials".to_owned(),
        ));
    }
    let host = url
        .host_str()
        .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            ServerError::InvalidArgument(format!("remote bundle url '{raw_url}' is missing a host"))
        })?;
    let private_allowed = policy.is_private_host_allowed(&host);

    match url.scheme() {
        "https" => {}
        "http" if private_allowed => {}
        other => {
            return Err(ServerError::Validation(format!(
                "refusing remote extension bundle scheme '{other}' for host '{host}' (HTTPS required unless explicitly listed in extensions.allow_private_registry_hosts)"
            )));
        }
    }
    if !policy.is_host_allowed(&host) {
        return Err(ServerError::Validation(format!(
            "remote extension host '{host}' is not permitted by extensions.allowed_install_hosts"
        )));
    }
    let Some(port) = url.port_or_known_default() else {
        return Err(ServerError::InvalidArgument(format!(
            "cannot resolve default port for url '{raw_url}'"
        )));
    };

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|err| {
            ServerError::Config(format!(
                "DNS lookup failed for remote bundle host '{host}': {err}"
            ))
        })?
        .collect();
    if resolved.is_empty() {
        return Err(ServerError::Config(format!(
            "DNS lookup returned no addresses for remote bundle host '{host}'"
        )));
    }
    if !private_allowed {
        for addr in &resolved {
            if is_disallowed_remote_ip(addr.ip()) {
                return Err(ServerError::Validation(format!(
                    "blocked SSRF download to non-public address '{}' resolved for host '{host}'",
                    addr.ip()
                )));
            }
        }
    }
    Ok(ResolvedHop {
        url,
        host,
        addrs: resolved,
    })
}

/// Downloads a remote `.tar.gz` extension bundle into a `0600` [`NamedTempFile`] enforcing
/// anti-SSRF on every hop, `policy.max_bytes`, and exact SHA-256 verification.
pub async fn fetch_remote_bundle_to_temp(
    initial_url: &str,
    expected_archive_sha256: &str,
    policy: &RemoteBundleFetchPolicy,
) -> Result<NamedTempFile> {
    let expected = expected_archive_sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&expected) {
        return Err(ServerError::InvalidArgument(format!(
            "invalid expected_archive_sha256 '{expected_archive_sha256}' (expected 64 hex chars)"
        )));
    }

    let mut current_url = initial_url.trim().to_owned();
    let mut response = None;
    for hop in 0..=MAX_REDIRECT_HOPS {
        let resolved = validate_and_resolve_hop(&current_url, policy).await?;
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(DOWNLOAD_TIMEOUT)
            .resolve_to_addrs(&resolved.host, &resolved.addrs)
            .build()
            .map_err(|err| {
                ServerError::Config(format!("build remote bundle HTTP client: {err}"))
            })?;
        let resp = client
            .get(resolved.url.clone())
            .send()
            .await
            .map_err(|err| {
                ServerError::Config(format!(
                    "failed to fetch remote extension bundle '{}': {err}",
                    resolved.url
                ))
            })?;
        if resp.status().is_redirection() {
            if hop == MAX_REDIRECT_HOPS {
                return Err(ServerError::Validation(format!(
                    "remote extension bundle exceeded maximum redirect hops ({MAX_REDIRECT_HOPS})"
                )));
            }
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    ServerError::Validation(
                        "remote extension bundle redirect missing Location header".to_owned(),
                    )
                })?;
            let next_url = resolved.url.join(location).map_err(|err| {
                ServerError::Validation(format!("invalid redirect Location '{location}': {err}"))
            })?;
            current_url = next_url.to_string();
            continue;
        }
        response = Some(resp);
        break;
    }

    let resp = response.ok_or_else(|| {
        ServerError::Config("remote extension bundle download ended without response".to_owned())
    })?;
    stream_verified_response(resp, &expected, policy.max_bytes).await
}

async fn stream_verified_response(
    mut resp: reqwest::Response,
    expected_sha256: &str,
    max_bytes: u64,
) -> Result<NamedTempFile> {
    if !resp.status().is_success() {
        return Err(ServerError::Config(format!(
            "remote extension bundle download failed with HTTP {}",
            resp.status()
        )));
    }
    if let Some(cl) = resp.content_length()
        && cl > max_bytes
    {
        return Err(ServerError::Validation(format!(
            "remote extension bundle Content-Length ({cl} bytes) exceeds max_remote_bundle_mb limit ({max_bytes} bytes)"
        )));
    }

    let mut tmp = NamedTempFile::new()?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0_u64;
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        ServerError::Config(format!(
            "failed reading remote extension bundle stream: {err}"
        ))
    })? {
        let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        downloaded = downloaded.saturating_add(len);
        if downloaded > max_bytes {
            return Err(ServerError::Validation(format!(
                "remote extension bundle exceeded maximum permitted size ({max_bytes} bytes)"
            )));
        }
        tmp.as_file_mut().write_all(&chunk)?;
        hasher.update(&chunk);
    }
    tmp.as_file_mut().flush()?;
    tmp.as_file_mut().seek(SeekFrom::Start(0))?;

    let actual = format_sha256(hasher.finalize().into());
    if actual != expected_sha256 {
        return Err(ServerError::Validation(format!(
            "remote extension bundle SHA-256 mismatch (expected '{expected_sha256}', downloaded '{actual}')"
        )));
    }
    Ok(tmp)
}

fn format_sha256(digest: [u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
