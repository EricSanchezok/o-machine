// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SHA-256 verified CLI self-update (`om update`), 24-hour cached GitHub Releases check,
//! and non-intrusive `stderr` drift notices (`update_available`, `skills_outdated`,
//! `server_version_skew`).

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use host::extension::{extract_file_from_tar_gz, install_executable_atomic, sha256_hex};
use host::fs::{ensure_secure_dir, write_json_atomic};
use host::theme::{muted, render_header, render_kv_table, success_badge, warning_badge};
use proto::extension::is_valid_sha256_hex;
use proto::{compare_semver, current_platform_target};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::task::JoinHandle;

use crate::cli::agent_skills::{
    AgentSkillTarget, check_local_skills_drift, read_agent_skills_stamp, sync_agent_skills,
    sync_agent_skills_to_dirs,
};
use crate::cli::ui::print_json;
use crate::env::{
    current_exe_path, detect_color_mode, is_update_check_disabled, release_api_base,
    release_download_base, resolve_home_dir,
};
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;
use crate::target::{ConnectionTarget, TargetOptions};

/// Default GitHub Releases REST API base URL for O-Machine.
pub const DEFAULT_RELEASE_API_BASE: &str = "https://api.github.com/repos/EricSanchezok/o-machine";
/// Default GitHub Releases asset download base URL for O-Machine.
pub const DEFAULT_RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/EricSanchezok/o-machine/releases/download";
const DEFAULT_RELEASE_WEB_BASE: &str = "https://github.com/EricSanchezok/o-machine";

const UPDATE_CACHE_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
const BACKGROUND_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const FOREGROUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const FOREGROUND_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUMS_BYTES: usize = 512 * 1024;
const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;

/// CLI arguments for `om update`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Args)]
pub struct UpdateArgs {
    /// Check for newer releases without downloading or replacing any binary.
    #[arg(long)]
    pub check: bool,
    /// Install a specific release tag (e.g. `v0.1.0-alpha.7` or `0.1.0-alpha.7`).
    #[arg(long)]
    pub version: Option<String>,
    /// Include GitHub pre-releases (auto-enabled when the running `om` binary is a pre-release).
    #[arg(long)]
    pub prerelease: bool,
    /// Skip automatic re-syncing of local agent skills after updating `om`.
    #[arg(long, conflicts_with = "skills_only")]
    pub no_skills: bool,
    /// Skip binary download and only re-sync local external agent skills.
    #[arg(long, conflicts_with_all = ["check", "version", "no_skills"])]
    pub skills_only: bool,
    /// Reinstall the resolved target release even when `om` is already at that version.
    #[arg(long)]
    pub force: bool,
    /// Also query the active paired `oms` server version to check client/server version skew.
    #[arg(long)]
    pub check_server: bool,
}

/// Persisted 24-hour release check cache stored at `<cli-dir>/update-check.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCache {
    /// Unix epoch milliseconds when GitHub Releases was last queried.
    pub checked_at_ms: i64,
    /// Version of `om` at the time of the check.
    pub current_version: String,
    /// Latest discovered release version without leading `v`.
    pub latest_version: String,
    /// Latest discovered GitHub release tag (e.g. `"v0.1.0-alpha.7"`).
    pub latest_tag: String,
    /// Channel queried (`"stable"` or `"prerelease"`).
    pub channel: String,
}

/// Optional server skew snapshot included when `--check-server` is passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerVersionCheck {
    /// Active paired machine profile alias or endpoint label.
    pub machine: String,
    /// Connected server version if reported by `StatusSnapshot.version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// `true` when `server_version` is known and differs from the local `om` version.
    pub version_mismatch: bool,
}

/// Structured machine-readable outcome returned by `om update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateReport {
    /// Running `om` version prior to update.
    pub current_version: String,
    /// Resolved target release version (without leading `v`).
    pub target_version: String,
    /// Resolved target GitHub release tag.
    pub target_tag: String,
    /// Release channel (`"stable"`, `"prerelease"`, `"pinned"`, or `"skills_only"`).
    pub channel: String,
    /// Host platform target (`<os>-<arch>`).
    pub platform: String,
    /// `true` when `target_version > current_version`.
    pub update_available: bool,
    /// `true` when the `om` binary on disk was replaced during this run.
    pub updated: bool,
    /// Verified lowercase hex SHA-256 of the downloaded archive when downloaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_sha256: Option<String>,
    /// Installed executable path when replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    /// `true` when local agent skills were re-synced during this run.
    pub skills_synced: bool,
    /// Optional manual instruction (for example, Windows `.zip` download link).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_note: Option<String>,
    /// Optional connected server version skew check (`--check-server`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerVersionCheck>,
}

/// Override configuration for testable update execution.
#[derive(Debug, Clone)]
pub struct UpdateEndpoints {
    /// GitHub Releases API base URL (e.g. `https://api.github.com/repos/EricSanchezok/o-machine`).
    pub api_base: String,
    /// Release download base URL (e.g. `https://github.com/EricSanchezok/o-machine/releases/download`).
    pub download_base: String,
    /// Explicitly allow non-loopback plaintext `http://`.
    pub allow_insecure_http: bool,
}

impl UpdateEndpoints {
    /// Resolves effective endpoints from process environment overrides and CLI security flags.
    #[must_use]
    pub fn from_env(allow_insecure_http: bool) -> Self {
        Self {
            api_base: release_api_base().unwrap_or_else(|| DEFAULT_RELEASE_API_BASE.to_owned()),
            download_base: release_download_base()
                .unwrap_or_else(|| DEFAULT_RELEASE_DOWNLOAD_BASE.to_owned()),
            allow_insecure_http,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GithubReleaseEntry {
    tag_name: String,
    #[serde(default)]
    draft: bool,
}

/// Returns `true` when a `SemVer` string carries a pre-release suffix (e.g. `0.1.0-alpha.7`).
#[must_use]
pub fn is_prerelease_version(version: &str) -> bool {
    version.trim().trim_start_matches('v').contains('-')
}

/// Extracts published GitHub release tags from a repository `releases.atom` XML feed.
#[must_use]
pub fn parse_release_tags_from_atom(atom_xml: &str) -> Vec<String> {
    const MARKER: &str = "/releases/tag/";
    let mut tags = Vec::new();
    let mut rest = atom_xml;
    while let Some(idx) = rest.find(MARKER) {
        let after = &rest[idx + MARKER.len()..];
        let end = after
            .find(|c: char| matches!(c, '"' | '\'' | '<' | '/' | '?' | '&') || c.is_whitespace())
            .unwrap_or(after.len());
        let tag = after[..end].trim();
        if !tag.is_empty() && !tags.iter().any(|existing| existing == tag) {
            tags.push(tag.to_owned());
        }
        rest = &after[end..];
    }
    tags
}

/// Parses a `SHA256SUMS` file and returns the validated 64-char lowercase hex digest for `filename`.
pub fn find_checksum_for_asset(checksums_text: &str, filename: &str) -> Result<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(raw_hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let clean_name = raw_name.trim_start_matches('*');
        if clean_name == filename {
            let hash = raw_hash.to_ascii_lowercase();
            if !is_valid_sha256_hex(&hash) {
                return Err(CliError::Config(format!(
                    "malformed SHA-256 digest for '{filename}' in SHA256SUMS"
                )));
            }
            return Ok(hash);
        }
    }
    Err(CliError::Config(format!(
        "archive '{filename}' not listed in SHA256SUMS"
    )))
}

/// Executes `om update`.
pub async fn run_update(
    target_opts: &TargetOptions,
    args: &UpdateArgs,
    json_out: bool,
) -> Result<()> {
    let layout = ClientLayout::new(&target_opts.cli_dir);
    let current_version = env!("CARGO_PKG_VERSION");

    if args.skills_only {
        let home = resolve_home_dir();
        let stamped = read_agent_skills_stamp(&layout);
        if let Some(stamp) = stamped
            && !stamp.targets.is_empty()
        {
            sync_agent_skills_to_dirs(&layout, &stamp.targets, true)?;
        } else {
            sync_agent_skills(&layout, AgentSkillTarget::Auto, &[], true, home.as_deref())?;
        }
        let server = if args.check_server {
            Some(check_connected_server_version(target_opts, current_version).await?)
        } else {
            None
        };
        let report = UpdateReport {
            current_version: current_version.to_owned(),
            target_version: current_version.to_owned(),
            target_tag: format!("v{current_version}"),
            channel: "skills_only".to_owned(),
            platform: current_platform_target(),
            update_available: false,
            updated: false,
            verified_sha256: None,
            binary_path: None,
            skills_synced: true,
            manual_note: None,
            server,
        };
        render_update_report(&report, json_out)?;
        return Ok(());
    }

    let endpoints = UpdateEndpoints::from_env(target_opts.allow_insecure_http);
    let dest_bin = if args.check {
        None
    } else {
        Some(current_exe_path().ok_or_else(|| {
            CliError::Config(
                "cannot resolve current `om` executable path for self-update".to_owned(),
            )
        })?)
    };

    let platform = current_platform_target();
    let mut report = execute_update_with(
        &layout,
        args,
        current_version,
        &platform,
        &endpoints,
        dest_bin.as_deref(),
        true,
    )
    .await?;

    if args.check_server {
        report.server =
            Some(check_connected_server_version(target_opts, &report.target_version).await?);
    }

    render_update_report(&report, json_out)?;
    Ok(())
}

/// Core testable update execution engine parameterized by endpoints, platform, and target binary path.
pub async fn execute_update_with(
    layout: &ClientLayout,
    args: &UpdateArgs,
    current_version: &str,
    platform: &str,
    endpoints: &UpdateEndpoints,
    dest_bin: Option<&Path>,
    run_post_sync_subprocess: bool,
) -> Result<UpdateReport> {
    let include_prerelease = args.prerelease || is_prerelease_version(current_version);
    let (target_tag, target_version, channel) = if let Some(raw_ver) = &args.version {
        let trimmed = raw_ver.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "--version must not be empty".to_owned(),
            ));
        }
        let clean_ver = trimmed.trim_start_matches('v').to_owned();
        let tag = format!("v{clean_ver}");
        (tag, clean_ver, "pinned".to_owned())
    } else {
        let release = fetch_latest_release(
            endpoints,
            include_prerelease,
            FOREGROUND_CONNECT_TIMEOUT,
            FOREGROUND_REQUEST_TIMEOUT,
        )
        .await?;
        let chan = if include_prerelease {
            "prerelease"
        } else {
            "stable"
        };
        let _ = write_update_cache(
            layout,
            current_version,
            &release.version,
            &release.tag,
            chan,
        );
        (release.tag, release.version, chan.to_owned())
    };

    let update_available = compare_semver(&target_version, current_version) == Ordering::Greater;

    if args.check || (!update_available && !args.force) {
        return Ok(UpdateReport {
            current_version: current_version.to_owned(),
            target_version,
            target_tag,
            channel,
            platform: platform.to_owned(),
            update_available,
            updated: false,
            verified_sha256: None,
            binary_path: None,
            skills_synced: false,
            manual_note: None,
            server: None,
        });
    }

    if platform.starts_with("windows-") {
        let zip_name = format!("o-machine-core-{target_tag}-{platform}.zip");
        let zip_url = format!("{}/{target_tag}/{zip_name}", endpoints.download_base);
        let sums_url = format!("{}/{target_tag}/SHA256SUMS", endpoints.download_base);
        return Ok(UpdateReport {
            current_version: current_version.to_owned(),
            target_version,
            target_tag,
            channel,
            platform: platform.to_owned(),
            update_available,
            updated: false,
            verified_sha256: None,
            binary_path: None,
            skills_synced: false,
            manual_note: Some(format!(
                "Windows self-update cannot overwrite a running executable in place. Download {zip_url} and verify its SHA-256 against {sums_url}."
            )),
            server: None,
        });
    }

    let dest_path = dest_bin.ok_or_else(|| {
        CliError::Config("target executable path is required to install an update".to_owned())
    })?;
    let actual_sha =
        download_verify_and_install(&target_tag, platform, endpoints, dest_path).await?;

    let mut skills_synced = false;
    if !args.no_skills
        && run_post_sync_subprocess
        && let Some(stamp) = read_agent_skills_stamp(layout)
    {
        skills_synced = resync_skills_with_new_binary(dest_path, layout, &stamp.targets).await;
    }

    Ok(UpdateReport {
        current_version: current_version.to_owned(),
        target_version,
        target_tag,
        channel,
        platform: platform.to_owned(),
        update_available,
        updated: true,
        verified_sha256: Some(actual_sha),
        binary_path: Some(dest_path.to_path_buf()),
        skills_synced,
        manual_note: None,
        server: None,
    })
}

async fn download_verify_and_install(
    target_tag: &str,
    platform: &str,
    endpoints: &UpdateEndpoints,
    dest_path: &Path,
) -> Result<String> {
    let archive_name = format!("o-machine-core-{target_tag}-{platform}.tar.gz");
    let sums_url = format!("{}/{target_tag}/SHA256SUMS", endpoints.download_base);
    let archive_url = format!("{}/{target_tag}/{archive_name}", endpoints.download_base);

    let sums_bytes = http_get_bytes(
        &sums_url,
        endpoints.allow_insecure_http,
        FOREGROUND_CONNECT_TIMEOUT,
        FOREGROUND_REQUEST_TIMEOUT,
        MAX_CHECKSUMS_BYTES,
    )
    .await?;
    let sums_text = String::from_utf8(sums_bytes)
        .map_err(|err| CliError::Config(format!("SHA256SUMS is not valid UTF-8: {err}")))?;
    let expected_sha = find_checksum_for_asset(&sums_text, &archive_name)?;

    let archive_bytes = http_get_bytes(
        &archive_url,
        endpoints.allow_insecure_http,
        FOREGROUND_CONNECT_TIMEOUT,
        FOREGROUND_REQUEST_TIMEOUT,
        MAX_ARCHIVE_BYTES,
    )
    .await?;
    let actual_sha = sha256_hex(&archive_bytes);
    if actual_sha != expected_sha {
        return Err(CliError::Config(format!(
            "SHA-256 checksum mismatch for {archive_name}: expected {expected_sha}, got {actual_sha}"
        )));
    }

    let om_bytes = extract_file_from_tar_gz(
        &archive_bytes,
        "om",
        u64::try_from(MAX_ARCHIVE_BYTES).unwrap_or(u64::MAX),
    )?;
    install_executable_atomic(dest_path, &om_bytes)?;
    Ok(actual_sha)
}

/// Emits non-intrusive cached update & local agent-skill drift notices strictly to `stderr`.
///
/// Performs purely local disk reads (`<1ms`, zero network I/O) and is a complete no-op when
/// `OMACHINE_NO_UPDATE_CHECK` is set.
pub fn emit_cached_drift_notices(layout: &ClientLayout, json_out: bool) {
    if is_update_check_disabled() {
        return;
    }
    let current_version = env!("CARGO_PKG_VERSION");

    if let Some(cache) = read_update_cache(layout)
        && compare_semver(&cache.latest_version, current_version) == Ordering::Greater
    {
        if json_out {
            let line = json!({
                "_notice": {
                    "kind": "update_available",
                    "current_version": current_version,
                    "latest_version": cache.latest_version,
                    "channel": cache.channel,
                    "action": "Run `om update`"
                }
            });
            eprintln!("{line}");
        } else {
            eprintln!(
                "[o-machine notice] Update available: v{current_version} -> v{} (run `om update`)",
                cache.latest_version
            );
        }
    }

    if let Some(drift) = check_local_skills_drift(layout) {
        if json_out {
            let line = json!({
                "_notice": {
                    "kind": "skills_outdated",
                    "cli_version": drift.cli_version,
                    "stamped_version": drift.stamped_version,
                    "action": "Run `om agent-skills sync`"
                }
            });
            eprintln!("{line}");
        } else {
            eprintln!(
                "[o-machine notice] Local agent skills are stale (synced v{}, CLI is v{}; run `om agent-skills sync`)",
                drift.stamped_version, drift.cli_version
            );
        }
    }
}

/// Emits a non-intrusive `stderr` notice when the connected `oms` server version differs from `om`.
pub fn emit_server_skew_notice(server_version: &str, json_out: bool) {
    if is_update_check_disabled() {
        return;
    }
    let cli_version = env!("CARGO_PKG_VERSION");
    if server_version == cli_version {
        return;
    }
    if json_out {
        let line = json!({
            "_notice": {
                "kind": "server_version_skew",
                "cli_version": cli_version,
                "server_version": server_version,
                "action": "Upgrade oms or om so versions match"
            }
        });
        eprintln!("{line}");
    } else {
        eprintln!(
            "[o-machine notice] Version mismatch: local om is v{cli_version}, connected oms is v{server_version}"
        );
    }
}

/// Spawns a bounded background release cache refresh if `update-check.json` is missing or >24h old.
///
/// Returns `None` immediately (`0ms`) when checks are disabled or the cache is fresh.
#[must_use]
pub fn maybe_spawn_update_cache_refresh(
    layout: &ClientLayout,
    allow_insecure_http: bool,
) -> Option<JoinHandle<()>> {
    if is_update_check_disabled() {
        return None;
    }
    let now = now_epoch_ms();
    if let Some(cache) = read_update_cache(layout)
        && now.saturating_sub(cache.checked_at_ms) < UPDATE_CACHE_TTL_MS
    {
        return None;
    }
    let layout_owned = layout.clone();
    let endpoints = UpdateEndpoints::from_env(allow_insecure_http);
    Some(tokio::spawn(async move {
        let current = env!("CARGO_PKG_VERSION");
        let include_prerelease = is_prerelease_version(current);
        let channel = if include_prerelease {
            "prerelease"
        } else {
            "stable"
        };
        if let Ok(rel) = fetch_latest_release(
            &endpoints,
            include_prerelease,
            BACKGROUND_CHECK_TIMEOUT,
            BACKGROUND_CHECK_TIMEOUT,
        )
        .await
        {
            let _ = write_update_cache(&layout_owned, current, &rel.version, &rel.tag, channel);
        }
    }))
}

/// Reads `<cli-dir>/update-check.json` if present and valid.
#[must_use]
pub fn read_update_cache(layout: &ClientLayout) -> Option<UpdateCache> {
    let raw = fs::read(layout.update_cache_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_update_cache(
    layout: &ClientLayout,
    current_version: &str,
    latest_version: &str,
    latest_tag: &str,
    channel: &str,
) -> Result<()> {
    ensure_secure_dir(layout.root_dir())?;
    let cache = UpdateCache {
        checked_at_ms: now_epoch_ms(),
        current_version: current_version.to_owned(),
        latest_version: latest_version.to_owned(),
        latest_tag: latest_tag.to_owned(),
        channel: channel.to_owned(),
    };
    write_json_atomic(&layout.update_cache_path(), &cache)?;
    Ok(())
}

struct ResolvedRelease {
    tag: String,
    version: String,
}

async fn fetch_latest_release(
    endpoints: &UpdateEndpoints,
    include_prerelease: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<ResolvedRelease> {
    if endpoints.api_base == DEFAULT_RELEASE_API_BASE
        && let Ok(resolved) = fetch_latest_release_via_web(
            include_prerelease,
            endpoints.allow_insecure_http,
            connect_timeout,
            request_timeout,
        )
        .await
    {
        return Ok(resolved);
    }

    fetch_latest_release_via_api(
        endpoints,
        include_prerelease,
        connect_timeout,
        request_timeout,
    )
    .await
}

async fn fetch_latest_release_via_web(
    include_prerelease: bool,
    allow_insecure_http: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<ResolvedRelease> {
    if include_prerelease {
        let atom_url = format!("{DEFAULT_RELEASE_WEB_BASE}/releases.atom");
        let bytes = http_get_bytes(
            &atom_url,
            allow_insecure_http,
            connect_timeout,
            request_timeout,
            MAX_API_RESPONSE_BYTES,
        )
        .await?;
        let xml = String::from_utf8(bytes)
            .map_err(|err| CliError::Config(format!("releases.atom is not valid UTF-8: {err}")))?;
        let tags = parse_release_tags_from_atom(&xml);
        return select_highest_semver_release(tags);
    }

    let latest_url = format!("{DEFAULT_RELEASE_WEB_BASE}/releases/latest");
    let client = build_http_client(false, allow_insecure_http, connect_timeout, request_timeout)?;
    let resp = client
        .get(&latest_url)
        .send()
        .await
        .map_err(|err| CliError::Config(format!("request to '{latest_url}' failed: {err}")))?;
    if !resp.status().is_success() {
        return Err(CliError::Config(format!(
            "request to '{latest_url}' failed with HTTP {}",
            resp.status()
        )));
    }
    let final_url = resp.url().as_str();
    let tag = final_url
        .rsplit("/releases/tag/")
        .next()
        .filter(|segment| *segment != final_url)
        .and_then(|segment| segment.split(['?', '#']).next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::Config(format!(
                "failed to resolve release tag from redirected URL '{final_url}'"
            ))
        })?;
    let version = tag.trim_start_matches('v').to_owned();
    Ok(ResolvedRelease {
        tag: tag.to_owned(),
        version,
    })
}

async fn fetch_latest_release_via_api(
    endpoints: &UpdateEndpoints,
    include_prerelease: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<ResolvedRelease> {
    if !include_prerelease {
        let url = format!("{}/releases/latest", endpoints.api_base);
        let bytes = http_get_bytes(
            &url,
            endpoints.allow_insecure_http,
            connect_timeout,
            request_timeout,
            MAX_API_RESPONSE_BYTES,
        )
        .await?;
        let entry: GithubReleaseEntry = serde_json::from_slice(&bytes).map_err(|err| {
            CliError::Config(format!("failed to parse GitHub release response: {err}"))
        })?;
        let version = entry.tag_name.trim().trim_start_matches('v').to_owned();
        if version.is_empty() {
            return Err(CliError::Config(
                "GitHub latest release returned an empty tag_name".to_owned(),
            ));
        }
        return Ok(ResolvedRelease {
            tag: entry.tag_name,
            version,
        });
    }

    let url = format!("{}/releases?per_page=10", endpoints.api_base);
    let bytes = http_get_bytes(
        &url,
        endpoints.allow_insecure_http,
        connect_timeout,
        request_timeout,
        MAX_API_RESPONSE_BYTES,
    )
    .await?;
    let entries: Vec<GithubReleaseEntry> = serde_json::from_slice(&bytes)
        .map_err(|err| CliError::Config(format!("failed to parse GitHub releases list: {err}")))?;
    let tags = entries
        .into_iter()
        .filter(|entry| !entry.draft)
        .map(|entry| entry.tag_name)
        .collect();
    select_highest_semver_release(tags)
}

fn select_highest_semver_release(tags: Vec<String>) -> Result<ResolvedRelease> {
    let mut best: Option<ResolvedRelease> = None;
    for tag in tags {
        let version = tag.trim().trim_start_matches('v').to_owned();
        if version.is_empty() {
            continue;
        }
        let is_newer = best
            .as_ref()
            .is_none_or(|curr| compare_semver(&version, &curr.version) == Ordering::Greater);
        if is_newer {
            best = Some(ResolvedRelease { tag, version });
        }
    }
    best.ok_or_else(|| {
        CliError::Config("no published releases found at GitHub Releases".to_owned())
    })
}

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    if host_port.starts_with("[::1]") {
        return true;
    }
    let host = host_port.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

fn build_http_client(
    loopback: bool,
    allow_insecure_http: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many HTTP redirects");
            }
            let next = attempt.url().as_str();
            if !next.starts_with("https://") && !is_loopback_http_url(next) && !allow_insecure_http
            {
                return attempt.error("refusing insecure non-HTTPS redirect");
            }
            attempt.follow()
        }))
        .user_agent(format!("o-machine-cli/{}", env!("CARGO_PKG_VERSION")));
    if loopback {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|err| CliError::Config(format!("failed to initialize HTTP client: {err}")))
}

async fn http_get_bytes(
    url: &str,
    allow_insecure_http: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let loopback = is_loopback_http_url(url);
    if !url.starts_with("https://") && !loopback && !allow_insecure_http {
        return Err(CliError::Config(format!(
            "refusing non-HTTPS release URL '{url}' (pass --allow-insecure-http to override)"
        )));
    }

    let client = build_http_client(
        loopback,
        allow_insecure_http,
        connect_timeout,
        request_timeout,
    )?;

    let mut resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|err| CliError::Config(format!("request to '{url}' failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(CliError::Config(format!(
            "request to '{url}' failed with HTTP {}",
            resp.status()
        )));
    }

    if let Some(len) = resp.content_length()
        && usize::try_from(len).unwrap_or(usize::MAX) > max_bytes
    {
        return Err(CliError::Config(format!(
            "response from '{url}' exceeds maximum permitted size ({max_bytes} bytes)"
        )));
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        CliError::Config(format!("failed reading response body from '{url}': {err}"))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CliError::Config(format!(
                "response from '{url}' exceeds maximum permitted size ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn resync_skills_with_new_binary(
    new_binary: &Path,
    layout: &ClientLayout,
    targets: &[PathBuf],
) -> bool {
    let mut cmd = Command::new(new_binary);
    cmd.arg("--cli-dir")
        .arg(layout.root_dir())
        .arg("agent-skills")
        .arg("sync")
        .arg("--force");
    for dir in targets {
        cmd.arg("--dir").arg(dir);
    }
    cmd.output().await.is_ok_and(|out| out.status.success())
}

async fn check_connected_server_version(
    target_opts: &TargetOptions,
    expected_cli_version: &str,
) -> Result<ServerVersionCheck> {
    let target = ConnectionTarget::resolve(target_opts)?;
    let snapshot = target.client.status().await?;
    let mismatch = snapshot
        .version
        .as_deref()
        .is_some_and(|v| v != expected_cli_version);
    Ok(ServerVersionCheck {
        machine: target.machine_label,
        server_version: snapshot.version,
        version_mismatch: mismatch,
    })
}

fn render_update_report(report: &UpdateReport, json_out: bool) -> Result<()> {
    if json_out {
        print_json(report)?;
        return Ok(());
    }
    let mode = detect_color_mode();
    if let Some(note) = &report.manual_note {
        println!("{}", warning_badge(note, mode));
    } else if report.updated {
        println!(
            "{}",
            success_badge(
                &format!(
                    "Updated om: v{} -> v{} (SHA-256 verified).",
                    report.current_version, report.target_version
                ),
                mode
            )
        );
    } else if report.channel == "skills_only" {
        println!(
            "{}",
            success_badge(
                &format!(
                    "Re-synced bundled local agent skills for om v{}.",
                    report.current_version
                ),
                mode
            )
        );
    } else if report.update_available {
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Update available: v{} -> v{} (run `om update` to install).",
                    report.current_version, report.target_version
                ),
                mode
            )
        );
    } else {
        println!(
            "{}",
            success_badge(
                &format!("om is already up to date (v{}).", report.current_version),
                mode
            )
        );
    }

    let mut rows = vec![
        ("Current Version", format!("v{}", report.current_version)),
        (
            "Target Version",
            format!("v{} ({})", report.target_version, report.channel),
        ),
        ("Platform", report.platform.clone()),
    ];
    if let Some(sha) = &report.verified_sha256 {
        rows.push(("Verified SHA-256", sha.clone()));
    }
    if let Some(bin) = &report.binary_path {
        rows.push(("Binary Path", bin.display().to_string()));
    }
    if report.skills_synced {
        rows.push(("Agent Skills", "synced".to_owned()));
    }
    if let Some(srv) = &report.server {
        let srv_str = match &srv.server_version {
            Some(v) if srv.version_mismatch => {
                format!(
                    "v{v} {} (machine: {})",
                    warning_badge("mismatch", mode),
                    srv.machine
                )
            }
            Some(v) => format!("v{v} (machine: {})", srv.machine),
            None => format!("{} (machine: {})", muted("unreported", mode), srv.machine),
        };
        rows.push(("Server Version", srv_str));
    }
    println!("{}", render_header("CLI Update", mode));
    println!("{}", render_kv_table(&rows, mode));
    Ok(())
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
