// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts for O-Machine's flat cloud-authoritative `Skill` primitive
//! (`SkillFile`, `SkillRecord`, `SkillSummary`, `SkillListResponse`, `SkillPutRequest`).
//!
//! Aligned with the `agentskills.io` directory specification (`SKILL.md` entry + optional
//! `references/`, `scripts/`, `assets/`) and Git/MCP SEP-2640 content-addressed file trees.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::id::{BlobId, SourceId};

/// Required entry filename inside every valid [`SkillRecord`].
pub const SKILL_ENTRY_FILE: &str = "SKILL.md";

/// Maximum ASCII length of a [`SkillRecord::name`] (`1..=64` ASCII `[a-z0-9-]`).
pub const MAX_SKILL_NAME_LEN: usize = 64;

/// Maximum UTF-8 character length of a [`SkillRecord::description`].
pub const MAX_SKILL_DESCRIPTION_CHARS: usize = 1_024;

/// Maximum UTF-8 byte length of a relative [`SkillFile::path`].
pub const MAX_SKILL_PATH_LEN: usize = 256;

/// Maximum number of files permitted inside a single [`SkillRecord`].
pub const MAX_SKILL_FILES: usize = 256;

/// Maximum aggregate raw byte size across all files inside a single [`SkillRecord`] (`64 MiB`).
pub const MAX_SKILL_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Canonical SHA-256 prefix required by [`SkillRecord::tree_sha256`] and `root_sha256`.
pub const SKILL_DIGEST_PREFIX: &str = "sha256:";

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

/// Validates an `agentskills.io`-aligned skill identifier:
/// `1..=64` ASCII lowercase letters, digits, and single internal hyphens (`[a-z0-9-]`).
#[must_use]
pub fn is_valid_skill_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_SKILL_NAME_LEN {
        return false;
    }
    let bytes = name.as_bytes();
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut prev_dash = false;
    for &b in bytes {
        if b == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_dash = false;
        } else {
            return false;
        }
    }
    true
}

/// Validates a clean normalized `POSIX` relative file path inside a skill directory
/// (e.g. `"SKILL.md"`, `"references/api.md"`, `"scripts/render.py"`).
///
/// Rejects empty paths, leading/trailing `/`, empty segments (`//`), `.` / `..`, backslashes,
/// NUL/control characters, Windows drive/forbidden characters, and reserved DOS device names.
#[must_use]
pub fn is_valid_skill_file_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_SKILL_PATH_LEN
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
    {
        return false;
    }
    for segment in path.split('/') {
        if !is_valid_skill_path_segment(segment) {
            return false;
        }
    }
    true
}

fn is_valid_skill_path_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.ends_with(' ')
        || segment.ends_with('.')
    {
        return false;
    }
    if segment.bytes().any(|b| {
        b < 0x20 || b == 0x7F || matches!(b, b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|')
    }) {
        return false;
    }
    let stem = segment.split('.').next().unwrap_or(segment);
    !WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Validates a canonical lowercase `"sha256:<64-hex>"` digest string.
#[must_use]
pub fn is_valid_sha256_digest(digest: &str) -> bool {
    let Some(hex) = digest.strip_prefix(SKILL_DIGEST_PREFIX) else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// One content-addressed file entry inside a [`SkillRecord`] tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillFile {
    /// Clean normalized `POSIX` relative path inside the skill root (e.g. `"SKILL.md"`).
    pub path: String,
    /// Content-addressed [`BlobId`] (`"sha256:<64-hex>"`) stored in `BlobStore`.
    pub blob_id: BlobId,
    /// Authoritative raw byte length of this file.
    pub size_bytes: u64,
    /// Whether executable permission (`0755` vs `0644`) should be preserved when materialized.
    #[serde(default, skip_serializing_if = "is_false")]
    pub executable: bool,
}

/// Full cloud-authoritative (or ephemeral remote) `Skill` manifest persisted in `oms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillRecord {
    /// Unique `agentskills.io`-aligned skill identifier (`1..=64` `[a-z0-9-]`).
    pub name: String,
    /// High-level Tier-1 description exposed to Foreground (`Zone 0B`) and Bots (`Zone B0C`).
    pub description: String,
    /// Owning source (`None` = durable cloud skill in `oms`; `Some(src)` = ephemeral remote skill).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceId>,
    /// Deterministic `"sha256:<64-hex>"` hash over `(name, description, sorted files)`.
    pub tree_sha256: String,
    /// Sorted unique relative file entries (always contains `"SKILL.md"`).
    pub files: Vec<SkillFile>,
    /// Last mutation timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

impl SkillRecord {
    /// Projects this full manifest into a lightweight [`SkillSummary`] (omitting `files`).
    #[must_use]
    pub fn to_summary(&self) -> SkillSummary {
        let total_bytes = self
            .files
            .iter()
            .fold(0_u64, |acc, f| acc.saturating_add(f.size_bytes));
        SkillSummary {
            name: self.name.clone(),
            description: self.description.clone(),
            source: self.source.clone(),
            tree_sha256: self.tree_sha256.clone(),
            file_count: self.files.len(),
            total_bytes,
            updated_at: self.updated_at,
        }
    }

    /// Validates every structural invariant on this [`SkillRecord`].
    pub fn validate(&self) -> Result<(), String> {
        if !is_valid_skill_name(&self.name) {
            return Err(format!("invalid skill name '{}'", self.name));
        }
        let desc = self.description.trim();
        if desc.is_empty() || desc.chars().count() > MAX_SKILL_DESCRIPTION_CHARS {
            return Err(format!(
                "skill '{}' description must be 1..={MAX_SKILL_DESCRIPTION_CHARS} characters",
                self.name
            ));
        }
        if !is_valid_sha256_digest(&self.tree_sha256) {
            return Err(format!(
                "skill '{}' has invalid tree_sha256 '{}'",
                self.name, self.tree_sha256
            ));
        }
        if self.files.is_empty() || self.files.len() > MAX_SKILL_FILES {
            return Err(format!(
                "skill '{}' must contain 1..={MAX_SKILL_FILES} files (got {})",
                self.name,
                self.files.len()
            ));
        }
        let mut seen = BTreeSet::new();
        let mut total_bytes: u64 = 0;
        let mut has_entry = false;
        let mut prev_path: Option<&str> = None;
        for file in &self.files {
            if !is_valid_skill_file_path(&file.path) {
                return Err(format!("invalid skill file path '{}'", file.path));
            }
            if !seen.insert(file.path.as_str()) {
                return Err(format!("duplicate skill file path '{}'", file.path));
            }
            if prev_path.is_some_and(|prev| prev >= file.path.as_str()) {
                return Err(format!(
                    "skill '{}' files must be sorted lexicographically by path",
                    self.name
                ));
            }
            prev_path = Some(file.path.as_str());
            if file.path == SKILL_ENTRY_FILE {
                has_entry = true;
            }
            total_bytes = total_bytes.saturating_add(file.size_bytes);
            if total_bytes > MAX_SKILL_TOTAL_BYTES {
                return Err(format!(
                    "skill '{}' exceeds maximum total size of {MAX_SKILL_TOTAL_BYTES} bytes",
                    self.name
                ));
            }
        }
        if !has_entry {
            return Err(format!(
                "skill '{}' must contain required entry file '{SKILL_ENTRY_FILE}'",
                self.name
            ));
        }
        Ok(())
    }
}

/// Lightweight skill catalog item returned by `skill.list` and projected into `Zone 0B` / `Zone B0C`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSummary {
    /// Unique `agentskills.io`-aligned skill identifier.
    pub name: String,
    /// High-level Tier-1 description.
    pub description: String,
    /// Owning source (`None` = durable cloud skill; `Some(src)` = ephemeral remote skill).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceId>,
    /// Deterministic `"sha256:<64-hex>"` tree hash for incremental diffing.
    pub tree_sha256: String,
    /// Number of files in this skill.
    pub file_count: usize,
    /// Aggregate raw byte size of all files in this skill.
    pub total_bytes: u64,
    /// Last mutation timestamp in Unix epoch milliseconds.
    pub updated_at: i64,
}

/// Response payload for Control Plane `"skill.list"`, supporting `if_none_match` short-circuiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillListResponse {
    /// Canonical `"sha256:<64-hex>"` hash over the sorted `(name, tree_sha256)` catalog.
    pub root_sha256: String,
    /// `true` when the caller supplied a matching `if_none_match` digest (omitting `skills`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub unchanged: bool,
    /// Sorted lightweight [`SkillSummary`] catalog (empty when `unchanged == true`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillSummary>,
}

/// One pre-uploaded file entry passed in [`SkillPutRequest::files`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillPutFile {
    /// Clean normalized `POSIX` relative path inside the skill root (e.g. `"SKILL.md"`).
    pub path: String,
    /// Existing [`BlobId`] already uploaded to `BlobStore`.
    pub blob_id: BlobId,
    /// Whether executable permission (`0755`) should be preserved when materialized.
    #[serde(default)]
    pub executable: bool,
}

/// Upsert payload for Control Plane `"skill.put"` and Bot built-in `install_skill`.
///
/// Exactly one of `content` (single-file `SKILL.md` text shorthand) or non-empty `files`
/// (multi-file Git-style content-addressed tree) must be provided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillPutRequest {
    /// Unique `agentskills.io`-aligned skill identifier (`1..=64` `[a-z0-9-]`).
    pub name: String,
    /// High-level Tier-1 description (`1..=1024` chars).
    pub description: String,
    /// Multi-file tree referencing pre-uploaded [`BlobId`]s (must include `"SKILL.md"`).
    #[serde(default)]
    pub files: Vec<SkillPutFile>,
    /// Single-file shorthand writing UTF-8 text directly as `"SKILL.md"`.
    #[serde(default)]
    pub content: Option<String>,
}
