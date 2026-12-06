// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side static extension registry (`registry.json`) loader, search, version/platform
//! resolver, and SHA-256-verified companion CLI downloader — zero dependency on `kernel` or `host`.

use std::cmp::Ordering;
use std::error::Error as StdError;
use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gateway::protocol::is_loopback_endpoint;
use gateway::{GatewayError, Result, is_secure_or_loopback_endpoint};
use proto::{
    ExtensionRegistryIndex, RegistryArtifact, RegistryExtensionEntry, is_valid_sha256_hex,
};
use sha2::{Digest as _, Sha256};
use url::Url;

/// Default official GitHub Releases static `registry.json` endpoint.
pub const DEFAULT_REGISTRY_URL: &str =
    "https://github.com/EricSanchezok/o-machine/releases/latest/download/registry.json";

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

/// Pure client-side fetcher and resolver for static `registry.json` extension catalogs.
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
    /// an HTTPS URL, loopback HTTP URL, `file://` URL, or local filesystem path.
    ///
    /// When `source` is a remote HTTP(S) URL, any artifact attempting to reference `file://`,
    /// local filesystem paths, or non-HTTP(S) schemes (as well as plaintext HTTP when
    /// `!allow_insecure_http`) is rejected fail-closed.
    pub async fn fetch_index(&self, source: &str) -> Result<ExtensionRegistryIndex> {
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
        let mut index: ExtensionRegistryIndex =
            serde_json::from_slice(&raw_bytes).map_err(|err| {
                GatewayError::Codec(format!(
                    "invalid extension registry JSON '{trimmed}': {err}"
                ))
            })?;
        resolve_relative_artifact_urls(&mut index, trimmed, self.allow_insecure_http)?;
        index.validate().map_err(GatewayError::InvalidArgument)?;
        Ok(index)
    }

    /// Filters registry entries by optional case-insensitive substring matching `id`, `name`, or
    /// `description`, returning one entry per matching `(id, version)` sorted by `(id ASC, version DESC)`.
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
                entry.id.as_str().to_ascii_lowercase().contains(q)
                    || entry
                        .name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(q))
                    || entry
                        .description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(q))
            })
            .collect();
        matches.sort_by(|a, b| {
            a.id.as_str()
                .cmp(b.id.as_str())
                .then_with(|| compare_versions(&b.version, &a.version))
        });
        matches
    }

    /// Resolves `<id>` (picking highest version) or `<id>@<version>` (exact version match) from `index`.
    pub fn resolve_entry<'a>(
        index: &'a ExtensionRegistryIndex,
        spec: &str,
    ) -> Result<&'a RegistryExtensionEntry> {
        let trimmed = spec.trim();
        let (id_str, wanted_ver) = match trimmed.split_once('@') {
            Some((id, ver)) => {
                if id.is_empty() || ver.is_empty() {
                    return Err(GatewayError::InvalidArgument(format!(
                        "invalid extension specifier '{spec}' (expected '<id>' or '<id>@<version>')"
                    )));
                }
                (id, Some(ver))
            }
            None => (trimmed, None),
        };
        let mut candidates: Vec<&RegistryExtensionEntry> = index
            .extensions
            .iter()
            .filter(|entry| entry.id.as_str() == id_str)
            .collect();
        if candidates.is_empty() {
            return Err(GatewayError::NotFound(format!(
                "extension '{id_str}' not found in registry"
            )));
        }
        if let Some(ver) = wanted_ver {
            return candidates
                .into_iter()
                .find(|entry| entry.version == ver)
                .ok_or_else(|| {
                    GatewayError::NotFound(format!(
                        "extension '{id_str}@{ver}' not found in registry"
                    ))
                });
        }
        candidates.sort_by(|a, b| compare_versions(&b.version, &a.version));
        candidates.into_iter().next().ok_or_else(|| {
            GatewayError::NotFound(format!("extension '{id_str}' not found in registry"))
        })
    }

    /// Downloads a single [`RegistryArtifact`] (such as a standalone `om-<id>` companion CLI)
    /// enforcing `max_bytes` and exact SHA-256 verification before returning bytes.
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

    async fn fetch_http_bytes(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>> {
        if !self.allow_insecure_http && !is_secure_or_loopback_endpoint(url) {
            return Err(GatewayError::InsecureEndpoint(format!(
                "refusing plaintext HTTP registry/artifact URL '{url}' (HTTPS required)"
            )));
        }
        let client = if is_loopback_endpoint(url) {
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
        if !allow_insecure_http && !is_secure_or_loopback_endpoint(&target) {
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
                if !allow_insecure_http && !is_secure_or_loopback_endpoint(&resolved_str) {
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

struct ParsedSemver<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    match (parse_semver_core(a), parse_semver_core(b)) {
        (Some(va), Some(vb)) => (va.major, va.minor, va.patch)
            .cmp(&(vb.major, vb.minor, vb.patch))
            .then_with(|| compare_prerelease(va.pre, vb.pre))
            .then_with(|| a.cmp(b)),
        // Strict total order: valid SemVer versions always sort higher than non-SemVer strings.
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

fn compare_prerelease(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => {
            for (ia, ib) in pa.split('.').zip(pb.split('.')) {
                let ord = match (parse_numeric_ident(ia), parse_numeric_ident(ib)) {
                    (Some(na), Some(nb)) => na.cmp(&nb),
                    // Per SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence
                    // than non-numeric identifiers.
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => ia.cmp(ib),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            pa.split('.').count().cmp(&pb.split('.').count())
        }
    }
}

fn parse_numeric_ident(ident: &str) -> Option<u64> {
    if ident.is_empty() || !ident.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ident.parse::<u64>().ok()
}

fn parse_semver_core(raw: &str) -> Option<ParsedSemver<'_>> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let without_build = trimmed.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        pre,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
