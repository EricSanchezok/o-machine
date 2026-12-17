// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! SEP-2640 (`io.modelcontextprotocol/skills`) discovery, strict path & frontmatter validation,
//! proof-of-possession resource materialization, and `BlobStore` deduplication for `extensions/mcp`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use futures_util::stream::{self, StreamExt as _};
use proto::BlobId;
use proto::event::BlobData;
use proto::skill::{
    MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, RemoteSkillSpec,
    SKILL_ENTRY_FILE, SkillPutFile, is_valid_sha256_digest, is_valid_skill_file_path,
    is_valid_skill_name, parse_skill_frontmatter,
};
use rmcp::model::{
    ReadResourceRequestParams, ResourceContents, Skill, SkillResource, SkillResources,
};
use rmcp::service::{Peer, RoleClient};
use sdk::CancelToken;
use tracing::warn;

use crate::contract::{McpServerSpec, McpSkillMountStatus, McpSkillSummary};
use crate::host_port::GatewayMcpHostPort;
use crate::schema::SkillManifestEntry;

const MAX_CONCURRENT_RESOURCE_READS: usize = 8;

/// Per-server in-memory proof-of-possession cache avoiding redundant `resources/read` and
/// `POST /v1/blobs` transfers on hot refreshes without trusting unverified remote digests.
#[derive(Debug, Default)]
pub(crate) struct VerifiedSkillBlobCache {
    /// Non-entry file digests previously read from this exact MCP server and verified.
    files: HashSet<String>,
    /// Verified `SKILL.md` digests mapped to their parsed frontmatter `(name, description)`.
    entries: HashMap<String, (String, String)>,
}

/// One validated file entry inside a [`PlannedSkill`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSkillFile {
    /// Clean normalized POSIX relative path inside the skill directory (e.g. `"SKILL.md"`).
    pub rel_path: String,
    /// Upstream `skill://...` resource URI.
    pub uri: String,
    /// Declared canonical `"sha256:<64-hex>"` digest.
    pub digest: String,
    /// Declared raw byte length.
    pub size_bytes: u64,
}

/// One SEP-2640 skill that passed static planning checks and is eligible for pinning & materialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSkill {
    /// Original skill name from `skills/list`.
    pub raw_name: String,
    /// Mounted O-Machine skill identifier.
    pub mounted_name: String,
    /// Upstream `skill://.../SKILL.md` resource URI.
    pub uri: String,
    /// Validated Tier-1 description from `skills/list`.
    pub description: String,
    /// Sorted unique relative file entries (always contains `"SKILL.md"`).
    pub files: Vec<PlannedSkillFile>,
    /// Aggregate declared byte size across all files.
    pub total_bytes: u64,
}

/// Output of static SEP-2640 skill planning (performed prior to anti-rug-pull pinning & downloads).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlannedSkillBundle {
    /// Valid static skills sorted by `mounted_name`.
    pub candidates: Vec<PlannedSkill>,
    /// Canonical manifest entries hashed alongside tools for anti-rug-pull pinning.
    pub manifest_entries: Vec<SkillManifestEntry>,
    /// Skills skipped during static validation/filtering, surfaced in `om mcp inspect`.
    pub skipped: Vec<McpSkillSummary>,
}

/// Output of proof-of-possession materialization ready for `MountedSkillRegistry`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct MaterializedSkillBundle {
    /// Ready-to-mount [`RemoteSkillSpec`] payloads backed by uploaded `BlobStore` blobs.
    pub specs: Vec<RemoteSkillSpec>,
    /// Complete per-skill diagnostic summaries (mounted + skipped) sorted by `raw_name`.
    pub summaries: Vec<McpSkillSummary>,
}

/// Validates and plans upstream SEP-2640 skills against `spec` filters and O-Machine limits
/// **before** any `resources/read` or `BlobStore` upload occurs.
#[must_use]
pub fn plan_server_skills(spec: &McpServerSpec, raw_skills: &[Skill]) -> PlannedSkillBundle {
    let allow_set: HashSet<&str> = spec.allow_skills.iter().map(String::as_str).collect();
    let deny_set: HashSet<&str> = spec.deny_skills.iter().map(String::as_str).collect();

    let mut ordered: Vec<&Skill> = raw_skills.iter().collect();
    ordered.sort_by(|a, b| {
        a.frontmatter
            .name
            .cmp(&b.frontmatter.name)
            .then_with(|| a.uri.cmp(&b.uri))
    });

    let mut seen_names = HashSet::with_capacity(ordered.len());
    let mut bundle = PlannedSkillBundle::default();

    for skill in ordered {
        let raw_name = skill.frontmatter.name.trim();
        if deny_set.contains(raw_name) || (!allow_set.is_empty() && !allow_set.contains(raw_name)) {
            continue;
        }
        match plan_single_skill(skill, &mut seen_names) {
            PlannedSkillOutcome::Accepted(planned) => {
                bundle.manifest_entries.push(SkillManifestEntry {
                    raw_name: planned.raw_name.clone(),
                    mounted_name: planned.mounted_name.clone(),
                    description: planned.description.clone(),
                    files: planned
                        .files
                        .iter()
                        .map(|f| (f.rel_path.clone(), f.digest.clone(), f.size_bytes))
                        .collect(),
                });
                bundle.candidates.push(planned);
            }
            PlannedSkillOutcome::Skipped(skipped) => {
                bundle.skipped.push(skipped);
            }
        }
    }

    bundle
}

/// Projects planned skills into `BlockedByPin` summaries (preserving static `skipped` entries)
/// when `McpPinPolicy::Strict` blocks mounting without fetching any resource bytes.
#[must_use]
pub(crate) fn summaries_blocked_by_pin(planned: &PlannedSkillBundle) -> Vec<McpSkillSummary> {
    let mut out = Vec::with_capacity(planned.candidates.len() + planned.skipped.len());
    for skill in &planned.candidates {
        out.push(McpSkillSummary {
            raw_name: skill.raw_name.clone(),
            mounted_name: skill.mounted_name.clone(),
            uri: skill.uri.clone(),
            description: skill.description.clone(),
            file_count: skill.files.len(),
            total_bytes: skill.total_bytes,
            status: McpSkillMountStatus::BlockedByPin,
            skip_reason: None,
        });
    }
    out.extend(planned.skipped.iter().cloned());
    out.sort_by(|a, b| a.raw_name.cmp(&b.raw_name).then_with(|| a.uri.cmp(&b.uri)));
    out
}

/// Materializes all `planned.candidates` into `BlobStore` with proof-of-possession verification,
/// `SKILL.md` frontmatter integrity checks, bounded 8-way concurrent `resources/read` + upload,
/// and per-read `read_timeout` selected against `shutdown`.
pub(crate) async fn materialize_server_skills(
    server_name: &str,
    peer: &Peer<RoleClient>,
    host: &Arc<GatewayMcpHostPort>,
    planned: &PlannedSkillBundle,
    cache: &mut VerifiedSkillBlobCache,
    read_timeout: Duration,
    shutdown: &CancelToken,
) -> MaterializedSkillBundle {
    let mut specs = Vec::with_capacity(planned.candidates.len());
    let mut summaries = planned.skipped.clone();

    for candidate in &planned.candidates {
        if shutdown.is_cancelled() {
            break;
        }
        match materialize_single_skill(peer, host, candidate, cache, read_timeout, shutdown).await {
            Ok(spec) => {
                summaries.push(McpSkillSummary {
                    raw_name: candidate.raw_name.clone(),
                    mounted_name: candidate.mounted_name.clone(),
                    uri: candidate.uri.clone(),
                    description: candidate.description.clone(),
                    file_count: candidate.files.len(),
                    total_bytes: candidate.total_bytes,
                    status: McpSkillMountStatus::Mounted,
                    skip_reason: None,
                });
                specs.push(spec);
            }
            Err(reason) => {
                warn!(
                    server = %server_name,
                    skill = %candidate.raw_name,
                    uri = %candidate.uri,
                    reason = %reason,
                    "skipping MCP SEP-2640 skill after verification or fetch failure"
                );
                summaries.push(McpSkillSummary {
                    raw_name: candidate.raw_name.clone(),
                    mounted_name: candidate.mounted_name.clone(),
                    uri: candidate.uri.clone(),
                    description: candidate.description.clone(),
                    file_count: candidate.files.len(),
                    total_bytes: candidate.total_bytes,
                    status: McpSkillMountStatus::Skipped,
                    skip_reason: Some(reason),
                });
            }
        }
    }

    summaries.sort_by(|a, b| a.raw_name.cmp(&b.raw_name).then_with(|| a.uri.cmp(&b.uri)));
    MaterializedSkillBundle { specs, summaries }
}

enum PlannedSkillOutcome {
    Accepted(PlannedSkill),
    Skipped(McpSkillSummary),
}

fn plan_single_skill(skill: &Skill, seen_names: &mut HashSet<String>) -> PlannedSkillOutcome {
    let raw_name = skill.frontmatter.name.trim().to_owned();
    let description = skill.frontmatter.description.trim().to_owned();
    let skip = |reason: String| {
        PlannedSkillOutcome::Skipped(McpSkillSummary {
            raw_name: raw_name.clone(),
            mounted_name: raw_name.clone(),
            uri: skill.uri.clone(),
            description: description.clone(),
            file_count: 0,
            total_bytes: 0,
            status: McpSkillMountStatus::Skipped,
            skip_reason: Some(reason),
        })
    };

    if let Err(err) = skill.validate() {
        return skip(format!("invalid SEP-2640 skill manifest: {err}"));
    }
    if !is_valid_skill_name(&raw_name) {
        return skip(format!(
            "skill name '{raw_name}' is not a valid ASCII [a-z0-9-] O-Machine skill identifier"
        ));
    }
    if description.is_empty() || description.chars().count() > MAX_SKILL_DESCRIPTION_CHARS {
        return skip(format!(
            "skill description must be 1..={MAX_SKILL_DESCRIPTION_CHARS} characters"
        ));
    }

    let resources = match &skill.resources {
        SkillResources::Files(files) => files,
        SkillResources::Dynamic => {
            return skip(
                "dynamic skill manifest unsupported (content-addressed file list required)"
                    .to_owned(),
            );
        }
        _ => {
            return skip("unsupported SEP-2640 skill resource mode".to_owned());
        }
    };

    let (files, total_bytes) = match collect_planned_skill_files(&skill.uri, resources) {
        Ok(pair) => pair,
        Err(reason) => return skip(reason),
    };

    if !seen_names.insert(raw_name.clone()) {
        return skip(format!(
            "duplicate skill name '{raw_name}' advertised by the same MCP server"
        ));
    }

    PlannedSkillOutcome::Accepted(PlannedSkill {
        mounted_name: raw_name.clone(),
        raw_name,
        uri: skill.uri.clone(),
        description,
        files,
        total_bytes,
    })
}

fn collect_planned_skill_files(
    skill_uri: &str,
    resources: &[SkillResource],
) -> std::result::Result<(Vec<PlannedSkillFile>, u64), String> {
    if resources.is_empty() || resources.len() > MAX_SKILL_FILES {
        return Err(format!(
            "skill must declare 1..={MAX_SKILL_FILES} files (got {})",
            resources.len()
        ));
    }

    let mut by_path: BTreeMap<String, PlannedSkillFile> = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    for res in resources {
        let Some(rel_path) = extract_relative_skill_path(skill_uri, &res.uri) else {
            return Err(format!(
                "resource URI '{}' does not map to a clean relative path under '{skill_uri}'",
                res.uri
            ));
        };
        if !is_valid_sha256_digest(&res.digest) {
            return Err(format!(
                "resource '{}' has invalid SHA-256 digest '{}'",
                res.uri, res.digest
            ));
        }
        total_bytes = total_bytes.saturating_add(res.size);
        if total_bytes > MAX_SKILL_TOTAL_BYTES {
            return Err(format!(
                "skill total size exceeds maximum of {MAX_SKILL_TOTAL_BYTES} bytes"
            ));
        }
        if by_path
            .insert(
                rel_path.clone(),
                PlannedSkillFile {
                    rel_path,
                    uri: res.uri.clone(),
                    digest: res.digest.clone(),
                    size_bytes: res.size,
                },
            )
            .is_some()
        {
            return Err(format!(
                "duplicate normalized relative path for resource '{}'",
                res.uri
            ));
        }
    }

    if !by_path.contains_key(SKILL_ENTRY_FILE) {
        return Err(format!(
            "skill manifest is missing required entry file '{SKILL_ENTRY_FILE}'"
        ));
    }

    Ok((by_path.into_values().collect(), total_bytes))
}

enum FileMaterializationRecord {
    Reused,
    VerifiedFile {
        digest: String,
    },
    VerifiedEntry {
        digest: String,
        name: String,
        description: String,
    },
}

async fn materialize_single_skill(
    peer: &Peer<RoleClient>,
    host: &Arc<GatewayMcpHostPort>,
    candidate: &PlannedSkill,
    cache: &mut VerifiedSkillBlobCache,
    read_timeout: Duration,
    shutdown: &CancelToken,
) -> std::result::Result<RemoteSkillSpec, String> {
    let expected_name = candidate.raw_name.clone();
    let expected_desc = candidate.description.clone();

    // Snapshot cache hit eligibility per file with owned items so `buffer_unordered` stays
    // unconditionally `Send` without HRTB lifetime bounds.
    let plan_items: Vec<(PlannedSkillFile, bool)> = candidate
        .files
        .iter()
        .map(|file| {
            let is_verified = if file.rel_path == SKILL_ENTRY_FILE {
                cache
                    .entries
                    .get(&file.digest)
                    .is_some_and(|(n, d)| n == &expected_name && d == &expected_desc)
            } else {
                cache.files.contains(&file.digest)
            };
            (file.clone(), is_verified)
        })
        .collect();

    let results: Vec<std::result::Result<(SkillPutFile, FileMaterializationRecord), String>> =
        stream::iter(plan_items)
            .map(|(file, already_verified)| {
                let peer = peer.clone();
                let host = Arc::clone(host);
                let expected_name = expected_name.clone();
                let expected_desc = expected_desc.clone();
                let shutdown = shutdown.clone();
                async move {
                    materialize_single_file(
                        peer,
                        host,
                        file,
                        already_verified,
                        expected_name,
                        expected_desc,
                        read_timeout,
                        shutdown,
                    )
                    .await
                }
            })
            .buffer_unordered(MAX_CONCURRENT_RESOURCE_READS)
            .collect()
            .await;

    let mut put_files = Vec::with_capacity(results.len());
    let mut newly_verified = Vec::with_capacity(results.len());
    for outcome in results {
        let (put_file, rec) = outcome?;
        put_files.push(put_file);
        newly_verified.push(rec);
    }

    for rec in newly_verified {
        match rec {
            FileMaterializationRecord::Reused => {}
            FileMaterializationRecord::VerifiedFile { digest } => {
                cache.files.insert(digest);
            }
            FileMaterializationRecord::VerifiedEntry {
                digest,
                name,
                description,
            } => {
                cache.entries.insert(digest, (name, description));
            }
        }
    }

    put_files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(RemoteSkillSpec {
        requires: Vec::new(),
        name: candidate.mounted_name.clone(),
        description: candidate.description.clone(),
        files: put_files,
    })
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn materialize_single_file(
    peer: Peer<RoleClient>,
    host: Arc<GatewayMcpHostPort>,
    file: PlannedSkillFile,
    already_verified: bool,
    expected_name: String,
    expected_desc: String,
    read_timeout: Duration,
    shutdown: CancelToken,
) -> std::result::Result<(SkillPutFile, FileMaterializationRecord), String> {
    let expected_blob_id = BlobId::new(&file.digest)
        .map_err(|err| format!("invalid digest BlobId '{}': {err}", file.digest))?;

    // Proof-of-possession fast path: ONLY skip `resources/read` when THIS MCP server previously
    // proved possession of `file.digest` (and `SKILL.md` frontmatter matched) AND BlobStore still
    // retains the blob.
    if already_verified {
        match host.head_blob(&expected_blob_id).await {
            Ok(true) => {
                return Ok((
                    SkillPutFile {
                        path: file.rel_path,
                        blob_id: expected_blob_id,
                        executable: false,
                    },
                    FileMaterializationRecord::Reused,
                ));
            }
            Ok(false) => {}
            Err(err) => {
                return Err(format!("blob head failed for '{}': {err}", file.rel_path));
            }
        }
    }

    let read_result = match shutdown
        .run_until_cancelled(tokio::time::timeout(
            read_timeout,
            peer.read_resource(ReadResourceRequestParams::new(file.uri.clone())),
        ))
        .await
    {
        Some(Ok(Ok(res))) => res,
        Some(Ok(Err(err))) => {
            return Err(format!("resources/read '{}' failed: {err}", file.uri));
        }
        Some(Err(_)) => {
            return Err(format!(
                "resources/read '{}' timed out after {}s",
                file.uri,
                read_timeout.as_secs()
            ));
        }
        None => {
            return Err(format!(
                "resources/read '{}' cancelled by shutdown",
                file.uri
            ));
        }
    };

    let (bytes, mime) = extract_resource_bytes(
        &file.uri,
        &file.rel_path,
        file.size_bytes,
        read_result.contents,
    )?;

    let checker = SkillResource::new(file.uri.clone(), file.digest.clone(), file.size_bytes);
    checker
        .verify(&bytes)
        .map_err(|err| format!("integrity check failed for '{}': {err}", file.rel_path))?;

    let verification_record = if file.rel_path == SKILL_ENTRY_FILE {
        verify_entry_frontmatter(&bytes, &expected_name, &expected_desc)?;
        FileMaterializationRecord::VerifiedEntry {
            digest: file.digest.clone(),
            name: expected_name,
            description: expected_desc,
        }
    } else {
        FileMaterializationRecord::VerifiedFile {
            digest: file.digest.clone(),
        }
    };

    // Possession is now cryptographically proven: avoid re-uploading if BlobStore already holds it.
    let exists = host
        .head_blob(&expected_blob_id)
        .await
        .map_err(|err| format!("blob head failed for '{}': {err}", file.rel_path))?;
    let blob_id = if exists {
        expected_blob_id
    } else {
        let filename = file.rel_path.rsplit('/').next().map(ToOwned::to_owned);
        let uploaded = host
            .upload_blob(BlobData::new(mime, filename, bytes))
            .await
            .map_err(|err| format!("blob upload failed for '{}': {err}", file.rel_path))?;
        if uploaded != expected_blob_id {
            return Err(format!(
                "uploaded BlobId '{}' did not match verified digest '{}' for '{}'",
                uploaded, file.digest, file.rel_path
            ));
        }
        uploaded
    };

    Ok((
        SkillPutFile {
            path: file.rel_path,
            blob_id,
            executable: false,
        },
        verification_record,
    ))
}

fn extract_resource_bytes(
    uri: &str,
    rel_path: &str,
    declared_size: u64,
    contents: Vec<ResourceContents>,
) -> std::result::Result<(Bytes, String), String> {
    if contents.len() != 1 {
        return Err(format!(
            "resources/read '{uri}' returned {} content item(s) (expected exactly 1)",
            contents.len()
        ));
    }
    let Some(item) = contents.into_iter().next() else {
        return Err(format!("resources/read '{uri}' returned empty contents"));
    };

    match item {
        ResourceContents::TextResourceContents {
            text, mime_type, ..
        } => {
            let mime = mime_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| infer_skill_file_mime(rel_path), str::to_owned);
            Ok((Bytes::from(text.into_bytes()), mime))
        }
        ResourceContents::BlobResourceContents {
            blob, mime_type, ..
        } => {
            let trimmed = blob.trim();
            let max_bytes =
                usize::try_from(declared_size.min(MAX_SKILL_TOTAL_BYTES)).unwrap_or(usize::MAX);
            let max_b64_len = (max_bytes / 3 + 2).saturating_mul(4);
            if trimmed.len() > max_b64_len {
                return Err(format!(
                    "base64 payload for '{uri}' exceeds declared size of {declared_size} bytes"
                ));
            }
            let decoded = BASE64_STANDARD
                .decode(trimmed)
                .map_err(|err| format!("invalid base64 resource payload for '{uri}': {err}"))?;
            let mime = mime_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| infer_skill_file_mime(rel_path), str::to_owned);
            Ok((Bytes::from(decoded), mime))
        }
        other => Err(format!(
            "unsupported resource content variant for '{uri}': {other:?}"
        )),
    }
}

/// Enforces SEP-2640's host-side frontmatter consistency requirement: the downloaded `SKILL.md`
/// must be UTF-8 and its YAML frontmatter `name` & `description` must match `skills/list`.
pub fn verify_entry_frontmatter(
    bytes: &[u8],
    expected_name: &str,
    expected_description: &str,
) -> std::result::Result<(), String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("'{SKILL_ENTRY_FILE}' must be valid UTF-8"))?;
    let parsed = parse_skill_frontmatter(text);
    let actual_name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("'{SKILL_ENTRY_FILE}' frontmatter is missing 'name'"))?;
    if actual_name != expected_name {
        return Err(format!(
            "'{SKILL_ENTRY_FILE}' frontmatter name '{actual_name}' does not match advertised '{expected_name}'"
        ));
    }
    let actual_desc = parsed
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("'{SKILL_ENTRY_FILE}' frontmatter is missing 'description'"))?;
    if actual_desc != expected_description {
        return Err(format!(
            "'{SKILL_ENTRY_FILE}' frontmatter description does not match advertised description"
        ));
    }
    Ok(())
}

/// Extracts and validates a clean POSIX relative path for `resource_uri` inside `skill_uri`'s
/// directory root (rejecting query/fragment components, path traversal, encoded slashes, and
/// non-UTF-8 escapes).
#[must_use]
pub fn extract_relative_skill_path(skill_uri: &str, resource_uri: &str) -> Option<String> {
    if skill_uri.contains(['?', '#']) || resource_uri.contains(['?', '#']) {
        return None;
    }
    let root_prefix = skill_uri
        .strip_suffix(SKILL_ENTRY_FILE)?
        .strip_suffix('/')?;
    let root_segments: Vec<String> = root_prefix
        .split('/')
        .map(percent_decode_utf8)
        .collect::<Option<Vec<_>>>()?;
    let res_raw_segments: Vec<&str> = resource_uri.split('/').collect();
    if res_raw_segments.len() <= root_segments.len() {
        return None;
    }
    for (root_seg, res_raw) in root_segments.iter().zip(res_raw_segments.iter()) {
        if percent_decode_utf8(res_raw).as_deref() != Some(root_seg.as_str()) {
            return None;
        }
    }

    let mut rel_segments = Vec::with_capacity(res_raw_segments.len() - root_segments.len());
    for raw_seg in &res_raw_segments[root_segments.len()..] {
        let decoded = percent_decode_utf8(raw_seg)?;
        if decoded.contains(['/', '\\', '\0']) {
            return None;
        }
        rel_segments.push(decoded);
    }
    let rel_path = rel_segments.join("/");
    is_valid_skill_file_path(&rel_path).then_some(rel_path)
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = decode_hex_nibble(bytes[i + 1])?;
            let lo = decode_hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn infer_skill_file_mime(rel_path: &str) -> String {
    let ext = rel_path
        .rsplit('.')
        .next()
        .map_or_default(str::to_ascii_lowercase);
    match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "txt" => "text/plain",
        "json" => "application/json",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "py" => "text/x-python",
        "sh" => "text/x-shellscript",
        "js" | "mjs" => "text/javascript",
        "ts" => "text/typescript",
        "rs" => "text/x-rust",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_owned()
}
