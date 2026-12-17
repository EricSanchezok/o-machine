// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side static extension registry (`registry.json` v2) loader, Ed25519 signature &
//! watermark verifier, contract provider resolver, and SHA-256 + Ed25519 verified companion CLI
//! downloader — zero dependency on `kernel` or `host`.

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::Read as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gateway::{GatewayError, Result};
use proto::extension::trust::{
    RegistryEnvelopeClaim, verify_trusted_cli_signature, verify_trusted_registry_envelope,
};
use proto::{
    ContractId, ExtensionRegistryIndex, ExtensionTrustStore, OFFICIAL_PUBLISHER, PackageId,
    RegistryArtifact, RegistryExtensionEntry, compare_semver, is_valid_sha256_hex,
};
use sha2::{Digest as _, Sha256};
use url::Url;

const STABLE_REGISTRY_URL: &str =
    "https://github.com/EricSanchezok/o-machine/releases/latest/download/registry.json";
const PRERELEASE_REGISTRY_URL: &str = concat!(
    "https://github.com/EricSanchezok/o-machine/releases/download/v",
    env!("CARGO_PKG_VERSION"),
    "/registry.json",
);

/// Default official GitHub Releases static `registry.json` endpoint.
///
/// Stable builds (`CARGO_PKG_VERSION_PRE == ""`) target `/releases/latest/download/registry.json`,
/// while pre-release builds (e.g. `0.1.0-alpha.8`) target their matching release tag
/// `/releases/download/v<CARGO_PKG_VERSION>/registry.json` because GitHub's `/releases/latest`
/// excludes pre-releases.
pub const DEFAULT_REGISTRY_URL: &str = if env!("CARGO_PKG_VERSION_PRE").is_empty() {
    STABLE_REGISTRY_URL
} else {
    PRERELEASE_REGISTRY_URL
};

const MAX_REGISTRY_INDEX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 10;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug)]
struct InsecureRedirectError(String);

impl fmt::Display for InsecureRedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for InsecureRedirectError {}

/// Pure client-side fetcher and resolver for static `registry.json` v2 extension catalogs.
#[derive(Debug, Clone)]
pub struct RegistryClient {
    allow_insecure_http: bool,
    loopback_client: reqwest::Client,
    remote_client: reqwest::Client,
}

impl Default for RegistryClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RegistryClient {
    /// Creates a [`RegistryClient`] enforcing HTTPS for non-loopback HTTP registries and redirects.
    #[must_use]
    pub fn new() -> Self {
        Self::with_insecure_http(false)
    }

    /// Creates a [`RegistryClient`] optionally permitting non-loopback plaintext `http://`.
    #[must_use]
    pub fn with_insecure_http(allow_insecure_http: bool) -> Self {
        let build_client = |no_proxy: bool| {
            let mut builder = reqwest::Client::builder()
                .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
                .timeout(DEFAULT_REQUEST_TIMEOUT)
                .redirect(build_redirect_policy(allow_insecure_http));
            if no_proxy {
                builder = builder.no_proxy();
            }
            builder.build().unwrap_or_else(|_| reqwest::Client::new())
        };
        Self {
            allow_insecure_http,
            loopback_client: build_client(true),
            remote_client: build_client(false),
        }
    }

    /// Fetches, parses, validates, and resolves relative artifact URLs in `registry.json` from
    /// an HTTPS URL, loopback HTTP URL, `file://` URL, or local filesystem path (without signature
    /// enforcement; prefer [`Self::fetch_verified_index`] for install flows).
    pub async fn fetch_index(&self, source: &str) -> Result<ExtensionRegistryIndex> {
        let (_, mut index) = self.fetch_raw_index(source).await?;
        resolve_relative_artifact_urls(&mut index, source.trim(), self.allow_insecure_http)?;
        index.validate().map_err(GatewayError::InvalidArgument)?;
        Ok(index)
    }

    /// Fetches `registry.json`, verifies its Ed25519 envelope signature, anti-rollback `sequence`,
    /// and anti-freeze `expires_at_ms` against `trust` BEFORE resolving relative URLs, and then
    /// validates the resolved catalog.
    ///
    /// Returns `(resolved_index, verified_sequence)` where `verified_sequence` is `Some(seq)` when
    /// cryptographically verified and `None` only when unsigned with `allow_unsigned == true`.
    pub async fn fetch_verified_index(
        &self,
        source: &str,
        trust: &ExtensionTrustStore,
        min_sequence: Option<u64>,
        now_ms: i64,
        allow_unsigned: bool,
    ) -> Result<(ExtensionRegistryIndex, Option<u64>)> {
        let (mut raw_value, mut index) = self.fetch_raw_index(source).await?;
        if let Some(obj) = raw_value.as_object_mut() {
            obj.remove("signature");
        }
        let verified_seq = verify_index_with_unsigned_value(
            &index,
            &raw_value,
            trust,
            min_sequence.unwrap_or(0),
            now_ms,
            allow_unsigned,
        )?;
        resolve_relative_artifact_urls(&mut index, source.trim(), self.allow_insecure_http)?;
        index.validate().map_err(GatewayError::InvalidArgument)?;
        Ok((index, verified_seq))
    }

    async fn fetch_raw_index(
        &self,
        source: &str,
    ) -> Result<(serde_json::Value, ExtensionRegistryIndex)> {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Err(GatewayError::InvalidArgument(
                "extension registry URL or path must not be empty".to_owned(),
            ));
        }
        let raw_bytes = if is_http_url(trimmed) {
            self.fetch_http_bytes(trimmed, MAX_REGISTRY_INDEX_BYTES)
                .await?
        } else {
            read_local_source_bytes(trimmed, MAX_REGISTRY_INDEX_BYTES)?
        };
        let raw_value: serde_json::Value = serde_json::from_slice(&raw_bytes).map_err(|err| {
            GatewayError::Codec(format!(
                "invalid extension registry JSON '{trimmed}': {err}"
            ))
        })?;
        let index: ExtensionRegistryIndex =
            serde_json::from_value(raw_value.clone()).map_err(|err| {
                GatewayError::Codec(format!(
                    "invalid extension registry JSON '{trimmed}': {err}"
                ))
            })?;
        Ok((raw_value, index))
    }

    /// Verifies a raw (pre-URL-resolution) [`ExtensionRegistryIndex`] against `trust`.
    ///
    /// Whenever `key_id` or `signature` is present, strict Ed25519, `min_sequence`, and
    /// `expires_at_ms` verification is ALWAYS enforced. Unsigned registries are rejected unless
    /// `allow_unsigned == true`.
    pub fn verify_index_signature(
        index: &ExtensionRegistryIndex,
        trust: &ExtensionTrustStore,
        min_sequence: Option<u64>,
        now_ms: i64,
        allow_unsigned: bool,
    ) -> Result<Option<u64>> {
        let mut unsigned = index.clone();
        unsigned.signature = None;
        let unsigned_val = serde_json::to_value(&unsigned).map_err(|err| {
            GatewayError::Codec(format!("failed serializing unsigned registry index: {err}"))
        })?;
        verify_index_with_unsigned_value(
            index,
            &unsigned_val,
            trust,
            min_sequence.unwrap_or(0),
            now_ms,
            allow_unsigned,
        )
    }

    /// Filters registry entries by optional case-insensitive substring matching `package`, `name`,
    /// `description`, or `provides` contracts, sorted by `(package ASC, SemVer DESC)`.
    #[must_use]
    pub fn search<'a>(
        index: &'a ExtensionRegistryIndex,
        query: Option<&str>,
    ) -> Vec<&'a RegistryExtensionEntry> {
        let needle = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_ascii_lowercase);
        let mut matches: Vec<&RegistryExtensionEntry> = index
            .extensions
            .iter()
            .filter(|entry| {
                let Some(q) = needle.as_deref() else {
                    return true;
                };
                entry.package.as_str().to_ascii_lowercase().contains(q)
                    || entry
                        .name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(q))
                    || entry
                        .description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(q))
                    || entry
                        .contracts
                        .provides
                        .iter()
                        .any(|c| c.to_string().to_ascii_lowercase().contains(q))
            })
            .collect();
        matches.sort_by(|a, b| {
            a.package
                .cmp(&b.package)
                .then_with(|| compare_semver(&b.version, &a.version))
        });
        matches
    }

    /// Resolves `<package>` / `<name>` (defaulting to `omachine/<name>`, picking highest `SemVer`)
    /// or `<package>@<version>` / `<name>@<version>` (exact version match) from `index`.
    pub fn resolve_entry<'a>(
        index: &'a ExtensionRegistryIndex,
        spec: &str,
    ) -> Result<&'a RegistryExtensionEntry> {
        let trimmed = spec.trim();
        let (pkg_str, wanted_ver) = match trimmed.split_once('@') {
            Some((pkg, ver)) => {
                if pkg.is_empty() || ver.is_empty() {
                    return Err(GatewayError::InvalidArgument(format!(
                        "invalid extension specifier '{spec}' (expected '<package>' or '<package>@<version>')"
                    )));
                }
                (pkg, Some(ver))
            }
            None => (trimmed, None),
        };
        let package = PackageId::parse_or_official_shorthand(pkg_str)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        let mut candidates: Vec<&RegistryExtensionEntry> = index
            .extensions
            .iter()
            .filter(|entry| entry.package == package)
            .collect();
        if candidates.is_empty() {
            return Err(GatewayError::NotFound(format!(
                "extension package '{package}' not found in registry"
            )));
        }
        if let Some(ver) = wanted_ver {
            return candidates
                .into_iter()
                .find(|entry| entry.version == ver)
                .ok_or_else(|| {
                    GatewayError::NotFound(format!(
                        "extension '{package}@{ver}' not found in registry"
                    ))
                });
        }
        candidates.sort_by(|a, b| compare_semver(&b.version, &a.version));
        candidates.into_iter().next().ok_or_else(|| {
            GatewayError::NotFound(format!(
                "extension package '{package}' not found in registry"
            ))
        })
    }

    /// Finds the highest-version entry per distinct [`PackageId`] in `index` whose `provides` set
    /// satisfies `required_contract`. Official `omachine/*` providers are ordered ahead of
    /// third-party packages.
    #[must_use]
    pub fn find_providers<'a>(
        index: &'a ExtensionRegistryIndex,
        required_contract: &ContractId,
    ) -> Vec<&'a RegistryExtensionEntry> {
        let mut best_by_pkg: BTreeMap<&PackageId, &RegistryExtensionEntry> = BTreeMap::new();
        for entry in &index.extensions {
            if !entry
                .contracts
                .provides
                .iter()
                .any(|provided| provided.satisfies(required_contract))
            {
                continue;
            }
            match best_by_pkg.get(&entry.package) {
                Some(existing)
                    if compare_semver(&entry.version, &existing.version)
                        != std::cmp::Ordering::Greater => {}
                _ => {
                    best_by_pkg.insert(&entry.package, entry);
                }
            }
        }
        let mut out: Vec<&RegistryExtensionEntry> = best_by_pkg.into_values().collect();
        out.sort_by(|a, b| {
            let a_official = a.package.publisher() == OFFICIAL_PUBLISHER;
            let b_official = b.package.publisher() == OFFICIAL_PUBLISHER;
            b_official
                .cmp(&a_official)
                .then_with(|| a.package.cmp(&b.package))
        });
        out
    }

    /// Downloads a single [`RegistryArtifact`] enforcing `max_bytes` and exact SHA-256 verification.
    pub async fn download_verified_artifact(
        &self,
        artifact: &RegistryArtifact,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let expected = artifact.sha256.trim().to_ascii_lowercase();
        if !is_valid_sha256_hex(&expected) {
            return Err(GatewayError::InvalidArgument(format!(
                "artifact has invalid sha256 '{}'",
                artifact.sha256
            )));
        }
        let url = artifact.url.trim();
        let bytes = if is_http_url(url) {
            self.fetch_http_bytes(url, max_bytes).await?
        } else {
            read_local_source_bytes(url, max_bytes)?
        };
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(GatewayError::InvalidArgument(format!(
                "downloaded artifact SHA-256 mismatch for '{url}' (expected '{expected}', got '{actual}')"
            )));
        }
        Ok(bytes)
    }

    /// Verifies the Ed25519 signature of a companion CLI artifact against `trust` and downloads
    /// its SHA-256-verified binary payload.
    pub async fn download_verified_cli_artifact(
        &self,
        entry: &RegistryExtensionEntry,
        platform: &str,
        trust: &ExtensionTrustStore,
        allow_unsigned: bool,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let artifact = entry.cli.get(platform).ok_or_else(|| {
            GatewayError::NotFound(format!(
                "companion CLI for '{}@{}' is not available on platform '{platform}'",
                entry.package, entry.version
            ))
        })?;
        match (&artifact.key_id, &artifact.signature) {
            (Some(key_id), Some(signature)) => {
                verify_trusted_cli_signature(
                    trust,
                    &entry.package,
                    &entry.version,
                    platform,
                    &artifact.sha256,
                    key_id,
                    signature,
                )
                .map_err(GatewayError::InvalidArgument)?;
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(GatewayError::InvalidArgument(format!(
                    "companion CLI artifact for '{}@{}' ({platform}) has partial signature metadata",
                    entry.package, entry.version
                )));
            }
            (None, None) => {
                if !allow_unsigned {
                    return Err(GatewayError::InvalidArgument(format!(
                        "unsigned companion CLI artifact for '{}@{}' ({platform}) rejected (pass --allow-unsigned for local dev builds)",
                        entry.package, entry.version
                    )));
                }
            }
        }
        self.download_verified_artifact(artifact, max_bytes).await
    }

    async fn fetch_http_bytes(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>> {
        if !self.allow_insecure_http && !is_secure_or_loopback_download_url(url) {
            return Err(GatewayError::InsecureEndpoint(format!(
                "refusing plaintext HTTP registry/artifact URL '{url}' (HTTPS required)"
            )));
        }
        let client = if is_loopback_download_url(url) {
            &self.loopback_client
        } else {
            &self.remote_client
        };
        let mut resp = client
            .get(url)
            .send()
            .await
            .map_err(|err| map_registry_reqwest_err(url, &err))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(GatewayError::Http {
                status: status.as_u16(),
                message: format!("registry request '{url}' failed with HTTP {status}"),
            });
        }
        if let Some(cl) = resp.content_length()
            && cl > max_bytes
        {
            return Err(GatewayError::PayloadTooLarge {
                max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            });
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| GatewayError::Http {
            status: status.as_u16(),
            message: format!("failed reading response body from '{url}': {err}"),
        })? {
            let next_len = u64::try_from(out.len())
                .unwrap_or(u64::MAX)
                .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if next_len > max_bytes {
                return Err(GatewayError::PayloadTooLarge {
                    max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
                });
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }
}

fn verify_index_with_unsigned_value(
    index: &ExtensionRegistryIndex,
    unsigned_index: &serde_json::Value,
    trust: &ExtensionTrustStore,
    min_sequence: u64,
    now_ms: i64,
    allow_unsigned: bool,
) -> Result<Option<u64>> {
    match (&index.key_id, &index.signature) {
        (Some(key_id), Some(signature)) => {
            verify_trusted_registry_envelope(
                trust,
                &RegistryEnvelopeClaim {
                    unsigned_index,
                    sequence: index.sequence,
                    expires_at_ms: index.expires_at_ms,
                    key_id,
                    signature,
                    min_sequence,
                    now_ms,
                },
            )
            .map_err(GatewayError::InvalidArgument)?;
            Ok(Some(index.sequence))
        }
        (Some(_), None) | (None, Some(_)) => Err(GatewayError::InvalidArgument(
            "registry.json has partial signature metadata (requires both key_id and signature)"
                .to_owned(),
        )),
        (None, None) => {
            if allow_unsigned {
                Ok(None)
            } else {
                Err(GatewayError::InvalidArgument(
                    "unsigned extension registry rejected (trust a registry key or pass --allow-unsigned for local dev registries)"
                        .to_owned(),
                ))
            }
        }
    }
}

fn build_redirect_policy(allow_insecure_http: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error(format!("too many redirects (max {MAX_REDIRECT_HOPS})"));
        }
        let target = attempt.url().as_str().to_owned();
        if !is_http_url(&target) {
            return attempt.error(InsecureRedirectError(format!(
                "refusing redirect to non-HTTP(S) URL '{target}'"
            )));
        }
        if !allow_insecure_http && !is_secure_or_loopback_download_url(&target) {
            return attempt.error(InsecureRedirectError(format!(
                "refusing insecure redirect to plaintext HTTP URL '{target}' (HTTPS required)"
            )));
        }
        attempt.follow()
    })
}

fn map_registry_reqwest_err(url: &str, err: &reqwest::Error) -> GatewayError {
    let mut source: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(cur) = source {
        if let Some(insecure) = cur.downcast_ref::<InsecureRedirectError>() {
            return GatewayError::InsecureEndpoint(insecure.0.clone());
        }
        source = cur.source();
    }
    GatewayError::Http {
        status: 0,
        message: format!("failed to fetch '{url}': {err}"),
    }
}

fn is_http_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Returns `true` when `raw` is a valid HTTP(S) download URL targeting a local loopback interface
/// (supporting query strings such as `?sig=...` used by signed artifact redirects).
fn is_loopback_download_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Domain(host)) => {
            host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case("localhost.")
        }
        Some(url::Host::Ipv4(v4)) => v4.is_loopback(),
        Some(url::Host::Ipv6(v6)) => IpAddr::V6(v6).to_canonical().is_loopback(),
        None => false,
    }
}

/// Returns `true` when `raw` is a valid HTTP(S) download/redirect URL (including presigned URLs
/// with query strings such as GitHub Release `release-assets.githubusercontent.com?...`) using
/// encrypted `https://` OR targeting a local loopback interface. Rejects embedded credentials.
fn is_secure_or_loopback_download_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.scheme() {
        "https" => parsed.host().is_some(),
        "http" => is_loopback_download_url(raw),
        _ => false,
    }
}

fn read_local_source_bytes(raw: &str, max_bytes: u64) -> Result<Vec<u8>> {
    let path = resolve_local_path(raw)?;
    let file = File::open(&path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(GatewayError::InvalidArgument(format!(
            "local registry/artifact path '{}' is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(GatewayError::PayloadTooLarge {
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
        });
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(GatewayError::PayloadTooLarge {
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
        });
    }
    Ok(buf)
}

fn resolve_local_path(raw: &str) -> Result<PathBuf> {
    if raw.to_ascii_lowercase().starts_with("file://") {
        let parsed = Url::parse(raw).map_err(|err| {
            GatewayError::InvalidArgument(format!("invalid file:// registry URL '{raw}': {err}"))
        })?;
        parsed
            .to_file_path()
            .map_err(|()| GatewayError::InvalidArgument(format!("invalid file:// path '{raw}'")))
    } else {
        Ok(PathBuf::from(raw))
    }
}

fn resolve_relative_artifact_urls(
    index: &mut ExtensionRegistryIndex,
    source: &str,
    allow_insecure_http: bool,
) -> Result<()> {
    let base_url = if is_http_url(source) {
        Some(Url::parse(source).map_err(|err| {
            GatewayError::InvalidArgument(format!("invalid registry URL '{source}': {err}"))
        })?)
    } else {
        None
    };
    let base_dir = if base_url.is_none() {
        let p = resolve_local_path(source)?;
        p.parent().map(Path::to_path_buf)
    } else {
        None
    };

    for entry in &mut index.extensions {
        for artifact in entry.bundles.values_mut().chain(entry.cli.values_mut()) {
            let trimmed = artifact.url.trim();
            if let Some(base) = &base_url {
                let resolved = if is_http_url(trimmed) {
                    Url::parse(trimmed).map_err(|err| {
                        GatewayError::InvalidArgument(format!(
                            "invalid artifact URL '{trimmed}': {err}"
                        ))
                    })?
                } else {
                    base.join(trimmed).map_err(|err| {
                        GatewayError::InvalidArgument(format!(
                            "invalid relative artifact URL '{trimmed}': {err}"
                        ))
                    })?
                };
                if !matches!(resolved.scheme(), "http" | "https") {
                    return Err(GatewayError::InvalidArgument(format!(
                        "remote registry artifact URL '{resolved}' uses disallowed scheme '{}' (expected http/https)",
                        resolved.scheme()
                    )));
                }
                let resolved_str = resolved.to_string();
                if !allow_insecure_http && !is_secure_or_loopback_download_url(&resolved_str) {
                    return Err(GatewayError::InsecureEndpoint(format!(
                        "remote registry artifact URL '{resolved_str}' uses plaintext HTTP (HTTPS required)"
                    )));
                }
                artifact.url = resolved_str;
            } else {
                if is_http_url(trimmed) || trimmed.to_ascii_lowercase().starts_with("file://") {
                    continue;
                }
                if let Some(dir) = &base_dir
                    && !Path::new(trimmed).is_absolute()
                {
                    artifact.url = dir.join(trimmed).display().to_string();
                }
            }
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
