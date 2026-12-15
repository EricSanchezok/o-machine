// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compile-time embedded operational skills sourced 1:1 from repository `skills/omachine-{ops,shared}/`
//! and uploaded as ephemeral `RemoteSkillSpec` trees conditioned on `ops@1.0` (`om`).
//!
//! Single-source-of-truth invariant: `skills/omachine-ops/` and `skills/omachine-shared/` are never
//! duplicated inside `extensions/ops/`; unit tests assert byte-for-byte parity with disk.

use bytes::Bytes;
use proto::event::BlobData;
use proto::skill::{RemoteSkillSpec, SKILL_ENTRY_FILE, SkillPutFile};
use proto::{ContractVersion, InterfaceContract, InterfaceRequirement};
use sdk::OMachineClient;

use crate::contract::{OPS_INTERFACE_NAME, OPS_TOOL_OM, OpsError, Result};

/// One compile-time embedded UTF-8 Markdown file inside a mounted operational skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSkillFile {
    /// Clean normalized POSIX path relative to the skill root (sorted lexicographically).
    pub path: &'static str,
    /// Raw UTF-8 Markdown content embedded from repository `skills/`.
    pub content: &'static str,
}

/// One compile-time embedded operational skill mounted by `oms-ext-ops`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedOpsSkill {
    /// Canonical `agentskills.io` identifier (e.g. `"omachine-ops"`).
    pub name: &'static str,
    /// Lexicographically sorted relative files (always includes `"SKILL.md"`).
    pub files: &'static [EmbeddedSkillFile],
}

/// Single-source operational skills mounted onto `oms` while `oms-ext-ops` is connected.
///
/// Intentionally omits `omachine-setup` (host/VPS bootstrap guidance does not apply to an
/// already-running server's Bot).
pub const EMBEDDED_OPS_SKILLS: &[EmbeddedOpsSkill] = &[
    EmbeddedOpsSkill {
        name: "omachine-ops",
        files: &[
            EmbeddedSkillFile {
                path: SKILL_ENTRY_FILE,
                content: include_str!("../../../skills/omachine-ops/SKILL.md"),
            },
            EmbeddedSkillFile {
                path: "references/diagnostics-and-chat.md",
                content: include_str!(
                    "../../../skills/omachine-ops/references/diagnostics-and-chat.md"
                ),
            },
            EmbeddedSkillFile {
                path: "references/embodied-and-skills.md",
                content: include_str!(
                    "../../../skills/omachine-ops/references/embodied-and-skills.md"
                ),
            },
            EmbeddedSkillFile {
                path: "references/extensions-and-mcp.md",
                content: include_str!(
                    "../../../skills/omachine-ops/references/extensions-and-mcp.md"
                ),
            },
            EmbeddedSkillFile {
                path: "references/models-and-config.md",
                content: include_str!(
                    "../../../skills/omachine-ops/references/models-and-config.md"
                ),
            },
        ],
    },
    EmbeddedOpsSkill {
        name: "omachine-shared",
        files: &[
            EmbeddedSkillFile {
                path: SKILL_ENTRY_FILE,
                content: include_str!("../../../skills/omachine-shared/SKILL.md"),
            },
            EmbeddedSkillFile {
                path: "references/output-and-introspection.md",
                content: include_str!(
                    "../../../skills/omachine-shared/references/output-and-introspection.md"
                ),
            },
            EmbeddedSkillFile {
                path: "references/security-and-approvals.md",
                content: include_str!(
                    "../../../skills/omachine-shared/references/security-and-approvals.md"
                ),
            },
            EmbeddedSkillFile {
                path: "references/updates-and-drift.md",
                content: include_str!(
                    "../../../skills/omachine-shared/references/updates-and-drift.md"
                ),
            },
        ],
    },
];

/// Extracts the YAML frontmatter `description` field from a `SKILL.md` document.
pub fn parse_frontmatter_description(skill_md: &str) -> Result<String> {
    let rest = skill_md
        .strip_prefix("---\n")
        .or_else(|| skill_md.strip_prefix("---\r\n"))
        .ok_or_else(|| OpsError::Execution("SKILL.md missing YAML frontmatter".to_owned()))?;
    let end = rest
        .find("\n---\n")
        .or_else(|| rest.find("\r\n---\r\n"))
        .ok_or_else(|| {
            OpsError::Execution("SKILL.md has unterminated YAML frontmatter".to_owned())
        })?;
    let fm = &rest[..end];
    for line in fm.lines() {
        if let Some(raw) = line.strip_prefix("description:") {
            let trimmed = raw.trim();
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| {
                    trimmed
                        .strip_prefix('\'')
                        .and_then(|s| s.strip_suffix('\''))
                })
                .unwrap_or(trimmed)
                .replace("\\\"", "\"");
            if !unquoted.trim().is_empty() {
                return Ok(unquoted);
            }
        }
    }
    Err(OpsError::Execution(
        "SKILL.md frontmatter missing non-empty description".to_owned(),
    ))
}

/// Returns the portable `ops@1.0` (`om`) prerequisite attached to all mounted operational skills.
pub fn ops_skill_requirements() -> Result<Vec<InterfaceRequirement>> {
    let interface = InterfaceContract::new(OPS_INTERFACE_NAME, ContractVersion::new(1, 0))
        .map_err(OpsError::InvalidArgument)?;
    Ok(vec![InterfaceRequirement {
        interface,
        operations: vec![OPS_TOOL_OM.to_owned()],
    }])
}

/// Uploads every embedded skill file to `BlobStore` and builds the [`RemoteSkillSpec`] list ready
/// for `ExtensionSender::sync_skills`.
pub async fn build_remote_skills(omachine: &OMachineClient) -> Result<Vec<RemoteSkillSpec>> {
    let requires = ops_skill_requirements()?;
    let mut specs = Vec::with_capacity(EMBEDDED_OPS_SKILLS.len());

    for skill in EMBEDDED_OPS_SKILLS {
        let entry = skill
            .files
            .iter()
            .find(|f| f.path == SKILL_ENTRY_FILE)
            .ok_or_else(|| {
                OpsError::Execution(format!("embedded skill '{}' missing SKILL.md", skill.name))
            })?;
        let description = parse_frontmatter_description(entry.content)?;

        let mut files = Vec::with_capacity(skill.files.len());
        for file in skill.files {
            let blob = BlobData::new(
                "text/markdown".to_owned(),
                Some(file.path.to_owned()),
                Bytes::from_static(file.content.as_bytes()),
            );
            let receipt = omachine.blobs().upload(blob).await.map_err(|err| {
                OpsError::Execution(format!(
                    "failed to upload blob for skill '{}/{}': {err}",
                    skill.name, file.path
                ))
            })?;
            files.push(SkillPutFile {
                path: file.path.to_owned(),
                blob_id: receipt.id,
                executable: false,
            });
        }

        specs.push(RemoteSkillSpec {
            name: skill.name.to_owned(),
            description,
            files,
            requires: requires.clone(),
        });
    }

    Ok(specs)
}
