// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bounded Hugging Face reachability auto-probe (`huggingface.co` vs `hf-mirror.com`) and
//! resumable-safe streaming atomic SHA-256 model artifact downloader.
//!
//! Mirror reachability thresholds mirror `extensions/workspace/src/network.rs` 1:1 so O-Machine
//! extensions behave symmetrically across global, Mainland China, and air-gapped hosts.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use sdk::CancelToken;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tracing::{debug, info, warn};

use crate::contract::{MemoryError, Result};
use crate::model::{ModelArtifactSpec, ModelBundleSpec};
use crate::util::{enforce_file_0600, ensure_dir_0700};

/// Default global Hugging Face Hub origin.
pub const HF_GLOBAL_ENDPOINT: &str = "https://huggingface.co";
/// Default Mainland China Hugging Face Hub mirror.
pub const HF_CHINA_MIRROR_ENDPOINT: &str = "https://hf-mirror.com";
/// Fast-path threshold (`400 ms`) under which global Hugging Face wins immediately.
pub const HF_PROBE_FAST_THRESHOLD_MS: u64 = 400;
/// Degraded global latency (`600 ms`) above which a `> 3x` faster mirror wins.
pub const HF_PROBE_DEGRADED_THRESHOLD_MS: u64 = 600;
/// Hard upper bound (`1_500 ms`) for the entire concurrent mirror probe.
pub const HF_PROBE_TIMEOUT_MS: u64 = 1_500;

const DOWNLOAD_CONNECT_TIMEOUT_SECS: u64 = 20;
const DOWNLOAD_READ_TIMEOUT_SECS: u64 = 60;
const HASH_READ_BUF_BYTES: usize = 64 * 1024;

/// Verified local filesystem paths for one cached ONNX model bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedModelPaths {
    /// Verified local path to the quantized `.onnx` graph file.
    pub model_path: PathBuf,
    /// Verified local path to the paired `tokenizer.json`.
    pub tokenizer_path: PathBuf,
}

/// Normalizes an optional Hugging Face base URL by trimming whitespace and stripping trailing `/`.
#[must_use]
pub fn normalize_hf_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Pure deterministic selector choosing the Hugging Face base URL from an optional explicit
/// override and observed global vs mirror probe RTTs.
#[must_use]
pub fn select_hf_endpoint(
    explicit: Option<&str>,
    global_rtt: Option<Duration>,
    mirror_rtt: Option<Duration>,
) -> String {
    if let Some(url) = explicit.and_then(normalize_hf_endpoint) {
        return url;
    }
    match (global_rtt, mirror_rtt) {
        (None, Some(_)) => HF_CHINA_MIRROR_ENDPOINT.to_owned(),
        (Some(global), Some(mirror))
            if global > Duration::from_millis(HF_PROBE_DEGRADED_THRESHOLD_MS)
                && mirror.saturating_mul(3) < global =>
        {
            HF_CHINA_MIRROR_ENDPOINT.to_owned()
        }
        _ => HF_GLOBAL_ENDPOINT.to_owned(),
    }
}

/// Resolves the best Hugging Face base URL using either an explicit override or a bounded `1.5 s`
/// concurrent HTTPS `HEAD` race between [`HF_GLOBAL_ENDPOINT`] and [`HF_CHINA_MIRROR_ENDPOINT`].
pub async fn resolve_hf_endpoint(explicit: Option<&str>) -> String {
    if let Some(url) = explicit.and_then(normalize_hf_endpoint) {
        return url;
    }

    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(1_200))
        .timeout(Duration::from_millis(HF_PROBE_TIMEOUT_MS))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("oms-ext-memory/", env!("CARGO_PKG_VERSION")))
        .build()
    else {
        return HF_GLOBAL_ENDPOINT.to_owned();
    };

    let global_fut = probe_single_endpoint(&client, HF_GLOBAL_ENDPOINT);
    let mirror_fut = probe_single_endpoint(&client, HF_CHINA_MIRROR_ENDPOINT);
    tokio::pin!(global_fut);
    tokio::pin!(mirror_fut);

    let mut global_rtt: Option<Option<Duration>> = None;
    let mut mirror_rtt: Option<Option<Duration>> = None;

    loop {
        tokio::select! {
            res = &mut global_fut, if global_rtt.is_none() => {
                if let Some(rtt) = res
                    && rtt <= Duration::from_millis(HF_PROBE_FAST_THRESHOLD_MS)
                {
                    return HF_GLOBAL_ENDPOINT.to_owned();
                }
                global_rtt = Some(res);
            }
            res = &mut mirror_fut, if mirror_rtt.is_none() => {
                mirror_rtt = Some(res);
            }
        }
        if let (Some(g), Some(m)) = (global_rtt, mirror_rtt) {
            return select_hf_endpoint(None, g, m);
        }
    }
}

/// Builds the Hugging Face `/resolve/<revision>/<repo_path>` download URL for one artifact.
#[must_use]
pub fn build_artifact_url(
    hf_endpoint: &str,
    bundle: &ModelBundleSpec,
    artifact: &ModelArtifactSpec,
) -> String {
    let base = hf_endpoint.trim().trim_end_matches('/');
    format!(
        "{base}/{}/resolve/{}/{}",
        bundle.repo_id, bundle.revision, artifact.repo_path
    )
}

/// Ensures both the ONNX model file and `tokenizer.json` for `bundle` exist locally under
/// `models_dir/<bundle.slug>/` and pass exact SHA-256 verification, streaming missing or corrupt
/// artifacts atomically via `.part` temporary files.
pub async fn ensure_model_bundle(
    models_dir: &Path,
    bundle: &ModelBundleSpec,
    hf_endpoint: &str,
    cancel: &CancelToken,
) -> Result<CachedModelPaths> {
    let bundle_dir = models_dir.join(bundle.slug);
    ensure_dir_0700(&bundle_dir)?;
    sweep_stale_part_files(
        &bundle_dir,
        &[
            bundle.model_file.local_filename,
            bundle.tokenizer_file.local_filename,
        ],
    );

    let model_path =
        ensure_single_artifact(&bundle_dir, bundle, &bundle.model_file, hf_endpoint, cancel)
            .await?;
    let tokenizer_path = ensure_single_artifact(
        &bundle_dir,
        bundle,
        &bundle.tokenizer_file,
        hf_endpoint,
        cancel,
    )
    .await?;

    Ok(CachedModelPaths {
        model_path,
        tokenizer_path,
    })
}

async fn ensure_single_artifact(
    bundle_dir: &Path,
    bundle: &ModelBundleSpec,
    artifact: &ModelArtifactSpec,
    hf_endpoint: &str,
    cancel: &CancelToken,
) -> Result<PathBuf> {
    let dest_path = bundle_dir.join(artifact.local_filename);
    if is_cached_artifact_valid(&dest_path, artifact).await? {
        debug!(
            model = bundle.model_id,
            file = artifact.local_filename,
            "reusing verified cached model artifact"
        );
        return Ok(dest_path);
    }

    if cancel.is_cancelled() {
        return Err(MemoryError::Cancelled);
    }

    let url = build_artifact_url(hf_endpoint, bundle, artifact);
    info!(
        model = bundle.model_id,
        file = artifact.local_filename,
        endpoint = hf_endpoint,
        expected_bytes = artifact.expected_bytes,
        "downloading local ONNX model artifact"
    );
    download_and_verify_artifact(&url, &dest_path, artifact, cancel).await?;
    Ok(dest_path)
}

async fn is_cached_artifact_valid(dest_path: &Path, artifact: &ModelArtifactSpec) -> Result<bool> {
    let Ok(meta) = fs::metadata(dest_path) else {
        return Ok(false);
    };
    if !meta.is_file() {
        return Ok(false);
    }
    if artifact.expected_bytes > 0 && meta.len() != artifact.expected_bytes {
        warn!(
            path = %dest_path.display(),
            actual_bytes = meta.len(),
            expected_bytes = artifact.expected_bytes,
            "cached model artifact size mismatch; re-downloading"
        );
        let _ = fs::remove_file(dest_path);
        let _ = fs::remove_file(verified_stamp_path(dest_path));
        return Ok(false);
    }

    let expected_stamp = build_verified_stamp(artifact.sha256, &meta);
    let stamp_path = verified_stamp_path(dest_path);
    if let Ok(existing_stamp) = fs::read_to_string(&stamp_path)
        && existing_stamp.trim() == expected_stamp
    {
        return Ok(true);
    }

    // Cache file exists without a matching verification stamp (e.g. pre-populated offline);
    // stream-verify its exact SHA-256 on a blocking thread before trusting it.
    let path_owned = dest_path.to_path_buf();
    let actual_hex = tokio::task::spawn_blocking(move || sha256_file_hex(&path_owned))
        .await
        .map_err(|err| {
            MemoryError::Embedder(format!("sha256 verification task failed: {err}"))
        })??;

    if actual_hex.eq_ignore_ascii_case(artifact.sha256) {
        let _ = write_verified_stamp(&stamp_path, &expected_stamp);
        return Ok(true);
    }

    warn!(
        path = %dest_path.display(),
        expected = artifact.sha256,
        actual = %actual_hex,
        "cached model artifact SHA-256 mismatch; removing and re-downloading"
    );
    let _ = fs::remove_file(dest_path);
    let _ = fs::remove_file(&stamp_path);
    Ok(false)
}

async fn download_and_verify_artifact(
    url: &str,
    dest_path: &Path,
    artifact: &ModelArtifactSpec,
    cancel: &CancelToken,
) -> Result<()> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(DOWNLOAD_CONNECT_TIMEOUT_SECS))
        .read_timeout(Duration::from_secs(DOWNLOAD_READ_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent(concat!("oms-ext-memory/", env!("CARGO_PKG_VERSION")));
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|err| MemoryError::Embedder(format!("build download HTTP client: {err}")))?;

    let mut resp = tokio::select! {
        () = cancel.cancelled() => return Err(MemoryError::Cancelled),
        res = client.get(url).send() => res.map_err(|err| {
            MemoryError::Embedder(format!("download '{url}' request failed: {err}"))
        })?,
    };

    if !resp.status().is_success() {
        return Err(MemoryError::Embedder(format!(
            "download '{url}' returned HTTP {}",
            resp.status()
        )));
    }

    let part_path = partial_download_path(dest_path);
    let _ = tokio::fs::remove_file(&part_path).await;
    let stream_res = stream_response_to_part(&mut resp, &part_path, artifact, cancel).await;
    if let Err(err) = stream_res {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(err);
    }

    if let Err(err) = tokio::fs::rename(&part_path, dest_path).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(MemoryError::Embedder(format!(
            "atomic rename '{}' -> '{}': {err}",
            part_path.display(),
            dest_path.display()
        )));
    }

    enforce_file_0600(dest_path);
    if let Ok(meta) = fs::metadata(dest_path) {
        let stamp = build_verified_stamp(artifact.sha256, &meta);
        let _ = write_verified_stamp(&verified_stamp_path(dest_path), &stamp);
    }
    Ok(())
}

async fn stream_response_to_part(
    resp: &mut reqwest::Response,
    part_path: &Path,
    artifact: &ModelArtifactSpec,
    cancel: &CancelToken,
) -> Result<()> {
    let mut file = tokio::fs::File::create(part_path).await.map_err(|err| {
        MemoryError::Embedder(format!(
            "create partial file '{}': {err}",
            part_path.display()
        ))
    })?;

    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    loop {
        let next_chunk = tokio::select! {
            () = cancel.cancelled() => return Err(MemoryError::Cancelled),
            chunk = resp.chunk() => chunk.map_err(|err| {
                MemoryError::Embedder(format!("read download stream chunk: {err}"))
            })?,
        };
        let Some(chunk) = next_chunk else {
            break;
        };
        total_bytes = total_bytes.saturating_add(u64::try_from(chunk.len()).unwrap_or(0));
        if artifact.expected_bytes > 0 && total_bytes > artifact.expected_bytes {
            return Err(MemoryError::Embedder(format!(
                "artifact '{}' exceeded expected byte length {} (received {total_bytes} bytes)",
                artifact.local_filename, artifact.expected_bytes
            )));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(|err| {
            MemoryError::Embedder(format!(
                "write partial file '{}': {err}",
                part_path.display()
            ))
        })?;
    }

    file.flush().await.map_err(|err| {
        MemoryError::Embedder(format!(
            "flush partial file '{}': {err}",
            part_path.display()
        ))
    })?;
    drop(file);

    if artifact.expected_bytes > 0 && total_bytes != artifact.expected_bytes {
        return Err(MemoryError::Embedder(format!(
            "artifact '{}' byte length mismatch: got {total_bytes}, expected {}",
            artifact.local_filename, artifact.expected_bytes
        )));
    }

    let actual_hex = encode_hex_lower(&hasher.finalize());
    if !actual_hex.eq_ignore_ascii_case(artifact.sha256) {
        return Err(MemoryError::Embedder(format!(
            "artifact '{}' SHA-256 mismatch: got {actual_hex}, expected {}",
            artifact.local_filename, artifact.sha256
        )));
    }
    Ok(())
}

async fn probe_single_endpoint(client: &reqwest::Client, base_url: &str) -> Option<Duration> {
    let started = Instant::now();
    let resp = client.head(base_url).send().await.ok()?;
    let status = resp.status();
    (status.is_success() || status.is_redirection()).then(|| started.elapsed())
}

fn is_loopback_url(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn sweep_stale_part_files(bundle_dir: &Path, filenames: &[&str]) {
    let Ok(entries) = fs::read_dir(bundle_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        let is_stale_part = filenames.iter().any(|filename| {
            name.strip_prefix(filename)
                .is_some_and(|rest| rest == ".part" || rest.starts_with(".part."))
        });
        if is_stale_part && entry.file_type().is_ok_and(|ft| ft.is_file()) {
            let path = entry.path();
            if fs::remove_file(&path).is_ok() {
                debug!(
                    path = %path.display(),
                    "removed stale partial ONNX model download"
                );
            }
        }
    }
}

fn partial_download_path(dest_path: &Path) -> PathBuf {
    let mut name = dest_path.as_os_str().to_os_string();
    let pid = std::process::id();
    let nonce: u64 = rand::random();
    name.push(format!(".part.{pid}.{nonce:016x}"));
    PathBuf::from(name)
}

fn verified_stamp_path(dest_path: &Path) -> PathBuf {
    let mut name = dest_path.as_os_str().to_os_string();
    name.push(".verified");
    PathBuf::from(name)
}

fn build_verified_stamp(sha256: &str, meta: &fs::Metadata) -> String {
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0_u128, |d| d.as_nanos());
    format!(
        "{}:{}:{mtime_nanos}",
        sha256.to_ascii_lowercase(),
        meta.len()
    )
}

fn write_verified_stamp(path: &Path, content: &str) -> Result<()> {
    fs::write(path, content)?;
    enforce_file_0600(path);
    Ok(())
}

fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; HASH_READ_BUF_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
