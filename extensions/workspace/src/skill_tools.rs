// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One-step workspace skill authoring capabilities (`install_skill` and `delete_skill`).
//!
//! Exposed on workspace capability groups only when `allow_skill_write = true` (default in
//! `oms`-supervised mode; opt-in in standalone/remote sidecar mode). Walks the target workspace
//! directory strictly through `cap-std`, auto-extracts `SKILL.md` YAML frontmatter, uploads only
//! new/changed blobs via [`sdk::SkillsApi::put_tree`], and immediately reconciles `$OM_SKILLS_DIR`
//! for strong read-your-own-writes consistency.

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::skill::{
    MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, SKILL_ENTRY_FILE, SkillRecord, is_valid_skill_name,
    parse_skill_frontmatter,
};
use sdk::{CancelToken, GatewayError, LocalSkillFile, OMachineClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::blob_bridge::detect_mime;
use crate::contract::{Result, TOOL_DELETE_SKILL, TOOL_INSTALL_SKILL, WorkspaceError};
use crate::path::WorkspaceDir;
use crate::skill_sync::SkillSyncer;

/// Parsed input arguments for `install_skill`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallSkillRequest {
    /// Workspace-relative directory containing `SKILL.md` (or a single `.md` file path).
    pub dir: String,
    /// Optional explicit skill name override (defaults to `SKILL.md` frontmatter `name`, then `dir` stem).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional explicit one-line description override (defaults to `SKILL.md` frontmatter `description`).
    #[serde(default)]
    pub description: Option<String>,
}

/// Structured receipt returned by `install_skill`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallSkillResponse {
    /// Authoritative cloud [`SkillRecord`] stored by OMS.
    pub skill: SkillRecord,
    /// Number of new or modified files uploaded to `BlobStore`.
    pub uploaded_files: usize,
    /// Number of unchanged files reused without re-uploading.
    pub reused_files: usize,
    /// Absolute local path inside `$OM_SKILLS_DIR` when immediately synchronized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_path: Option<String>,
}

/// Parsed input arguments for `delete_skill`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteSkillRequest {
    /// Exact name of the cloud skill to delete from OMS.
    pub name: String,
}

/// Structured receipt returned by `delete_skill`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteSkillResponse {
    /// Target skill name.
    pub name: String,
    /// `true` if a cloud skill was deleted, `false` if no skill with `name` existed.
    pub deleted: bool,
}

/// Builds the [`CapabilitySpec`] definitions for `install_skill` and `delete_skill`.
#[must_use]
pub fn skill_write_capability_specs() -> [CapabilitySpec; 2] {
    [
        CapabilitySpec {
            name: TOOL_INSTALL_SKILL.to_owned(),
            description: "Publish or update an OMS cloud Skill directly from a workspace directory (containing SKILL.md) or a single markdown file; auto-extracts YAML frontmatter name/description, skips unchanged blobs, and immediately syncs $OM_SKILLS_DIR.".to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["dir"],
                "properties": {
                    "dir": { "type": "string", "description": "Workspace-relative skill directory (containing SKILL.md) or single markdown file" },
                    "name": { "type": "string", "description": "Optional skill name override (defaults to SKILL.md frontmatter name, then dir basename)" },
                    "description": { "type": "string", "description": "Optional one-line description override (defaults to SKILL.md frontmatter description)" }
                }
            }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
        },
        CapabilitySpec {
            name: TOOL_DELETE_SKILL.to_owned(),
            description: "Delete a cloud-authoritative Skill from OMS by exact name and immediately remove it from $OM_SKILLS_DIR.".to_owned(),
            params_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Exact skill name to delete" }
                }
            }),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
        },
    ]
}

/// Walks `req.dir` inside `workspace_dir`, auto-parses `SKILL.md` frontmatter, incrementally
/// publishes the skill to OMS via [`sdk::SkillsApi::put_tree`], and immediately reconciles
/// `skill_sync` for read-your-own-writes consistency.
pub async fn install_skill(
    workspace_dir: Arc<WorkspaceDir>,
    omachine: &OMachineClient,
    skill_sync: Option<&Arc<SkillSyncer>>,
    req: InstallSkillRequest,
    cancel: &CancelToken,
) -> Result<InstallSkillResponse> {
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let raw_dir = req.dir.trim().to_owned();
    if raw_dir.is_empty() {
        return Err(WorkspaceError::InvalidArgument(
            "install_skill requires a non-empty workspace-relative 'dir'".to_owned(),
        ));
    }

    let dir_for_walk = raw_dir.clone();
    let collected = tokio::task::spawn_blocking(move || {
        workspace_dir.collect_skill_tree(&dir_for_walk, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES)
    })
    .await
    .map_err(|err| WorkspaceError::Process(format!("skill directory walk panicked: {err}")))??;

    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let entry = collected
        .iter()
        .find(|f| f.path == SKILL_ENTRY_FILE)
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(format!(
                "skill directory '{raw_dir}' must contain required entry file '{SKILL_ENTRY_FILE}'"
            ))
        })?;
    let entry_text = std::str::from_utf8(&entry.bytes).map_err(|_| {
        WorkspaceError::InvalidArgument(format!(
            "'{SKILL_ENTRY_FILE}' in '{raw_dir}' must be valid UTF-8"
        ))
    })?;
    let frontmatter = parse_skill_frontmatter(entry_text);

    let name = resolve_skill_name(req.name.as_deref(), frontmatter.name.as_deref(), &raw_dir)?;
    let description = resolve_skill_description(
        req.description.as_deref(),
        frontmatter.description.as_deref(),
    )?;

    let local_files: Vec<LocalSkillFile> = collected
        .into_iter()
        .map(|f| {
            let mime = detect_mime(Path::new(&f.path), &f.bytes);
            LocalSkillFile {
                path: f.path,
                mime,
                bytes: Bytes::from(f.bytes),
                executable: f.executable,
            }
        })
        .collect();

    let outcome = omachine
        .skills()
        .put_tree(&name, &description, local_files, cancel)
        .await
        .map_err(|err| map_gateway_err("skill.put", err))?;

    let synced_path = sync_after_mutation(skill_sync, Some(&outcome.skill.name), cancel).await?;
    Ok(InstallSkillResponse {
        skill: outcome.skill,
        uploaded_files: outcome.uploaded_files,
        reused_files: outcome.reused_files,
        synced_path,
    })
}

/// Deletes a cloud skill by name via OMS `"skill.delete"` and immediately reconciles `skill_sync`.
pub async fn delete_skill(
    omachine: &OMachineClient,
    skill_sync: Option<&Arc<SkillSyncer>>,
    req: DeleteSkillRequest,
    cancel: &CancelToken,
) -> Result<DeleteSkillResponse> {
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let name = req.name.trim().to_owned();
    if !is_valid_skill_name(&name) {
        return Err(WorkspaceError::InvalidArgument(format!(
            "invalid skill name '{}'",
            req.name
        )));
    }

    let deleted = cancel
        .run_until_cancelled(omachine.skills().delete(&name))
        .await
        .ok_or(WorkspaceError::Cancelled)?
        .map_err(|err| map_gateway_err("skill.delete", err))?;

    if deleted {
        let _ = sync_after_mutation(skill_sync, None, cancel).await?;
    }
    Ok(DeleteSkillResponse { name, deleted })
}

async fn sync_after_mutation(
    skill_sync: Option<&Arc<SkillSyncer>>,
    installed_name: Option<&str>,
    cancel: &CancelToken,
) -> Result<Option<String>> {
    let Some(syncer) = skill_sync else {
        return Ok(None);
    };
    match syncer.sync_now(cancel).await {
        Ok(snap) => Ok(installed_name.map(|n| snap.skills_dir.join(n).display().to_string())),
        Err(WorkspaceError::Cancelled) => Err(WorkspaceError::Cancelled),
        Err(err) => {
            warn!(
                error = %err,
                "post-mutation skill sync failed; scheduling background retry"
            );
            syncer.request_sync(None);
            Ok(None)
        }
    }
}

fn resolve_skill_name(
    explicit: Option<&str>,
    frontmatter: Option<&str>,
    raw_dir: &str,
) -> Result<String> {
    let candidate = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| frontmatter.map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| infer_name_from_dir(raw_dir))
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(
                "skill name is required (set YAML frontmatter 'name' in SKILL.md or pass 'name')"
                    .to_owned(),
            )
        })?;
    if !is_valid_skill_name(candidate) {
        return Err(WorkspaceError::InvalidArgument(format!(
            "invalid skill name '{candidate}' (must be 1..=64 ASCII [a-z0-9._-], starting with [a-z0-9])"
        )));
    }
    Ok(candidate.to_owned())
}

fn infer_name_from_dir(raw_dir: &str) -> Option<&str> {
    let trimmed = raw_dir.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    let last = trimmed.rsplit(['/', '\\']).next()?;
    if last.is_empty() || last == "." || last == ".." {
        return None;
    }
    let is_markdown = Path::new(last)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"));
    if is_markdown {
        Path::new(last).file_stem().and_then(|s| s.to_str())
    } else {
        Some(last)
    }
}

fn resolve_skill_description(explicit: Option<&str>, frontmatter: Option<&str>) -> Result<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| frontmatter.map(str::trim).filter(|s| !s.is_empty()))
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            WorkspaceError::InvalidArgument(
                "skill description is required (set YAML frontmatter 'description' in SKILL.md or pass 'description')"
                    .to_owned(),
            )
        })
}

fn map_gateway_err(op: &str, err: GatewayError) -> WorkspaceError {
    match err {
        GatewayError::Unauthorized(msg) | GatewayError::Forbidden(msg) => {
            WorkspaceError::Unauthorized(format!("{op} unauthorized: {msg}"))
        }
        GatewayError::InvalidArgument(msg) => WorkspaceError::InvalidArgument(msg),
        GatewayError::NotFound(msg) => WorkspaceError::NotFound(msg),
        GatewayError::Closed(msg) if msg == "cancelled" => WorkspaceError::Cancelled,
        other => WorkspaceError::Transport(format!("{op} failed: {other}")),
    }
}
