// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One-step workspace skill authoring capabilities (`install_skill` and `delete_skill`).
//!
//! Exposed on workspace capability groups only when `allow_skill_write = true` (default in
//! `oms`-supervised mode; opt-in in standalone/remote sidecar mode). Walks the target workspace
//! path strictly through `cap-std`, auto-extracts `SKILL.md` YAML frontmatter via
//! [`proto::skill::resolve_skill_metadata`], uploads only new/changed blobs via
//! [`sdk::SkillsApi::put_tree`], and immediately reconciles `$OMACHINE_SKILLS_DIR` for strong
//! read-your-own-writes consistency.

use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use proto::capability::{CapabilitySpec, InterruptPolicy};
use proto::skill::{
    MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, SKILL_ENTRY_FILE, SkillRecord, is_valid_skill_name,
    resolve_skill_metadata,
};
use sdk::{CancelToken, GatewayError, LocalSkillFile, OMachineClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::blob_bridge::detect_mime;
use crate::contract::{Result, TOOL_DELETE_SKILL, TOOL_INSTALL_SKILL, WorkspaceError};
use crate::env::OMACHINE_SKILLS_DIR;
use crate::path::WorkspaceDirs;
use crate::skill_sync::SkillSyncer;

/// Parsed input arguments for `install_skill`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallSkillRequest {
    /// Workspace-relative directory containing `SKILL.md` or a single Markdown file path.
    pub path: String,
    /// Optional explicit skill name override (defaults to `SKILL.md` frontmatter `name`, then path stem).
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
    /// Absolute local path inside `$OMACHINE_SKILLS_DIR` when immediately synchronized.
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
            description: format!(
                "Publish or update a cloud Skill directly from a workspace directory (containing SKILL.md) or a single markdown file; auto-extracts YAML frontmatter name/description, skips unchanged files, and immediately syncs ${OMACHINE_SKILLS_DIR}."
            ),
            params_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Skill directory (containing SKILL.md) or single markdown file, relative to workspace root or an absolute path inside the workspace" },
                    "name": { "type": "string", "description": "Optional skill name override (defaults to SKILL.md frontmatter name, then path basename)" },
                    "description": { "type": "string", "description": "Optional one-line description override (defaults to SKILL.md frontmatter description)" }
                },
                "additionalProperties": false
            }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        },
        CapabilitySpec {
            name: TOOL_DELETE_SKILL.to_owned(),
            description: format!(
                "Delete a cloud Skill by exact name and immediately remove it from ${OMACHINE_SKILLS_DIR}."
            ),
            params_schema: json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "Exact skill name to delete" }
                },
                "additionalProperties": false
            }),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        },
    ]
}

/// Walks `req.path` inside `workspace_dirs`, resolves canonical `SKILL.md` metadata, incrementally
/// publishes the skill to OMS via [`sdk::SkillsApi::put_tree`], and immediately reconciles
/// `skill_sync` for read-your-own-writes consistency.
pub async fn install_skill(
    workspace_dirs: Arc<WorkspaceDirs>,
    omachine: &OMachineClient,
    skill_sync: Option<&Arc<SkillSyncer>>,
    req: InstallSkillRequest,
    cancel: &CancelToken,
) -> Result<InstallSkillResponse> {
    if cancel.is_cancelled() {
        return Err(WorkspaceError::Cancelled);
    }

    let raw_path = req.path.trim().to_owned();
    if raw_path.is_empty() {
        return Err(WorkspaceError::InvalidArgument(
            "install_skill requires a non-empty 'path'".to_owned(),
        ));
    }

    let path_for_walk = raw_path.clone();
    let collected = tokio::task::spawn_blocking(move || {
        workspace_dirs.collect_skill_tree(&path_for_walk, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES)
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
                "skill path '{raw_path}' must contain required entry file '{SKILL_ENTRY_FILE}'"
            ))
        })?;
    let entry_text = std::str::from_utf8(&entry.bytes).map_err(|_| {
        WorkspaceError::InvalidArgument(format!(
            "'{SKILL_ENTRY_FILE}' in '{raw_path}' must be valid UTF-8"
        ))
    })?;
    let resolved = resolve_skill_metadata(
        entry_text,
        req.name.as_deref(),
        req.description.as_deref(),
        Some(&raw_path),
    )
    .map_err(WorkspaceError::InvalidArgument)?;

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
        .put_tree(&resolved.name, &resolved.description, local_files, cancel)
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
