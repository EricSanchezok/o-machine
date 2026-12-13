// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `skill.{list,get,put,delete}` cloud-authoritative Skill catalog domain sub-client plus shared
//! SHA-256 incremental tree uploader (`SkillsApi::put_tree`).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use bytes::Bytes;
use futures_util::stream::{self, StreamExt as _};
use proto::BlobId;
use proto::cancel::CancelToken;
use proto::event::BlobData;
use proto::skill::{
    MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, SKILL_DIGEST_PREFIX,
    SKILL_ENTRY_FILE, SkillListResponse, SkillPutFile, SkillPutRequest, SkillRecord,
    is_valid_skill_file_path, is_valid_skill_name,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

const MAX_CONCURRENT_BLOB_UPLOADS: usize = 8;

/// One locally read file ready for incremental content-addressed upload via [`SkillsApi::put_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSkillFile {
    /// Clean normalized `POSIX` relative path inside the skill directory (e.g. `"SKILL.md"`).
    pub path: String,
    /// IANA MIME type recorded on `BlobStore` upload.
    pub mime: String,
    /// Raw file payload bytes.
    pub bytes: Bytes,
    /// Whether Unix executable bit (`0755`) should be preserved when materialized.
    pub executable: bool,
}

/// Result of an incremental [`SkillsApi::put_tree`] upload and upsert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPutTreeOutcome {
    /// Authoritative [`SkillRecord`] returned by OMS `"skill.put"`.
    pub skill: SkillRecord,
    /// Number of new or changed files uploaded to `BlobStore`.
    pub uploaded_files: usize,
    /// Number of unchanged files skipped because their SHA-256 `BlobId` was already pinned.
    pub reused_files: usize,
}

/// Zero-cost borrowed sub-client for cloud-authoritative Skill RPCs (`skill.*`).
#[derive(Debug, Clone, Copy)]
pub struct SkillsApi<'a>(pub(super) &'a OMachineClient);

impl SkillsApi<'_> {
    /// Lists lightweight [`proto::skill::SkillSummary`] entries (`"skill.list"`), short-circuiting
    /// with `unchanged = true` when `if_none_match` matches the server's `root_sha256`.
    pub async fn list(&self, if_none_match: Option<&str>) -> Result<SkillListResponse> {
        let req = match if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tag) => json!({ "if_none_match": tag }),
            None => json!({}),
        };
        let payload = self.0.control_ok("skill.list", req).await?;
        decode_value("skill.list", payload)
    }

    /// Fetches one full [`SkillRecord`] (including its sorted file manifest) by exact `name` (`"skill.get"`).
    pub async fn get(&self, name: &str) -> Result<Option<SkillRecord>> {
        let payload = self
            .0
            .control_ok("skill.get", json!({ "name": name }))
            .await?;
        decode_field("skill.get", payload, "skill")
    }

    /// Creates or updates a cloud-authoritative Skill (`"skill.put"`).
    pub async fn put(&self, req: &SkillPutRequest) -> Result<SkillRecord> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("encode skill.put request failed: {err}"))
        })?;
        let payload = self.0.control_ok("skill.put", body).await?;
        decode_field("skill.put", payload, "skill")
    }

    /// Deletes a cloud-authoritative Skill by `name` (`"skill.delete"`), returning `true` if removed.
    pub async fn delete(&self, name: &str) -> Result<bool> {
        let payload = self
            .0
            .control_ok("skill.delete", json!({ "name": name }))
            .await?;
        decode_field("skill.delete", payload, "deleted")
    }

    /// Validates a local skill file tree, diffs SHA-256 digests against any existing OMS skill
    /// to skip re-uploading unchanged blobs, uploads only new/changed files with bounded 8-way
    /// concurrency, and atomically commits `"skill.put"`.
    pub async fn put_tree(
        &self,
        name: &str,
        description: &str,
        files: Vec<LocalSkillFile>,
        cancel: &CancelToken,
    ) -> Result<SkillPutTreeOutcome> {
        let clean_name = name.trim();
        if !is_valid_skill_name(clean_name) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid skill name '{name}'"
            )));
        }
        let clean_desc = description.trim();
        if clean_desc.is_empty() || clean_desc.chars().count() > MAX_SKILL_DESCRIPTION_CHARS {
            return Err(GatewayError::InvalidArgument(format!(
                "skill description must be 1..={MAX_SKILL_DESCRIPTION_CHARS} characters"
            )));
        }
        let staged = validate_and_hash_tree(files)?;

        if cancel.is_cancelled() {
            return Err(GatewayError::Closed("cancelled".to_owned()));
        }
        let existing = cancel
            .run_until_cancelled(self.get(clean_name))
            .await
            .ok_or_else(|| GatewayError::Closed("cancelled".to_owned()))??;
        let existing_blobs: HashSet<BlobId> = match existing {
            Some(rec) if rec.source.is_some() => {
                return Err(GatewayError::InvalidArgument(format!(
                    "cannot overwrite remote skill '{clean_name}' owned by another source"
                )));
            }
            Some(rec) => rec.files.into_iter().map(|f| f.blob_id).collect(),
            None => HashSet::new(),
        };

        let mut to_upload = Vec::new();
        let mut seen_uploads = HashSet::new();
        let mut reused_files = 0_usize;
        let mut put_files = Vec::with_capacity(staged.len());

        for entry in staged {
            let blob_id = entry.blob_id.clone();
            put_files.push(SkillPutFile {
                path: entry.file.path.clone(),
                blob_id: blob_id.clone(),
                executable: entry.file.executable,
            });
            if existing_blobs.contains(&blob_id) {
                reused_files += 1;
            } else if seen_uploads.insert(blob_id) {
                to_upload.push(entry);
            }
        }

        let uploaded_files = upload_missing_blobs(self.0, to_upload, cancel).await?;
        let req = SkillPutRequest {
            name: clean_name.to_owned(),
            description: clean_desc.to_owned(),
            files: put_files,
            content: None,
            requires: Vec::new(),
        };
        let skill = cancel
            .run_until_cancelled(self.put(&req))
            .await
            .ok_or_else(|| GatewayError::Closed("cancelled".to_owned()))??;

        Ok(SkillPutTreeOutcome {
            skill,
            uploaded_files,
            reused_files,
        })
    }
}

struct HashedSkillFile {
    file: LocalSkillFile,
    blob_id: BlobId,
}

fn validate_and_hash_tree(files: Vec<LocalSkillFile>) -> Result<Vec<HashedSkillFile>> {
    if files.is_empty() {
        return Err(GatewayError::InvalidArgument(
            "skill directory contains no files".to_owned(),
        ));
    }
    if files.len() > MAX_SKILL_FILES {
        return Err(GatewayError::InvalidArgument(format!(
            "skill exceeds maximum of {MAX_SKILL_FILES} files (got {})",
            files.len()
        )));
    }

    let mut by_path: BTreeMap<String, LocalSkillFile> = BTreeMap::new();
    let mut total_bytes = 0_u64;
    for mut file in files {
        let trimmed = file.path.trim().to_owned();
        if !is_valid_skill_file_path(&trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid skill file path '{}'",
                file.path
            )));
        }
        if by_path.contains_key(&trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "duplicate skill file path '{trimmed}'"
            )));
        }
        let len = u64::try_from(file.bytes.len()).unwrap_or(u64::MAX);
        total_bytes = total_bytes.saturating_add(len);
        if total_bytes > MAX_SKILL_TOTAL_BYTES {
            return Err(GatewayError::InvalidArgument(format!(
                "skill total size exceeds maximum of {MAX_SKILL_TOTAL_BYTES} bytes"
            )));
        }
        file.path.clone_from(&trimmed);
        by_path.insert(trimmed, file);
    }

    if !by_path.contains_key(SKILL_ENTRY_FILE) {
        return Err(GatewayError::InvalidArgument(format!(
            "skill files must include required entry file '{SKILL_ENTRY_FILE}'"
        )));
    }

    let mut out = Vec::with_capacity(by_path.len());
    for (_, file) in by_path {
        let blob_id = compute_content_blob_id(&file.bytes)?;
        out.push(HashedSkillFile { file, blob_id });
    }
    Ok(out)
}

async fn upload_missing_blobs(
    client: &OMachineClient,
    to_upload: Vec<HashedSkillFile>,
    cancel: &CancelToken,
) -> Result<usize> {
    if to_upload.is_empty() {
        return Ok(0);
    }
    let count = to_upload.len();
    let mut uploads = stream::iter(to_upload)
        .map(|entry| {
            let client = client.clone();
            let cancel = cancel.clone();
            async move {
                let filename = entry.file.path.rsplit('/').next().map(str::to_owned);
                let data = BlobData::new(entry.file.mime, filename, entry.file.bytes);
                let receipt = cancel
                    .run_until_cancelled(client.blobs().upload(data))
                    .await
                    .ok_or_else(|| GatewayError::Closed("cancelled".to_owned()))??;
                if receipt.id != entry.blob_id {
                    return Err(GatewayError::Codec(format!(
                        "uploaded blob digest mismatch for '{}': expected {}, got {}",
                        entry.file.path, entry.blob_id, receipt.id
                    )));
                }
                Ok::<(), GatewayError>(())
            }
        })
        .buffer_unordered(MAX_CONCURRENT_BLOB_UPLOADS);

    while let Some(res) = uploads.next().await {
        res?;
    }
    Ok(count)
}

fn compute_content_blob_id(bytes: &[u8]) -> Result<BlobId> {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(SKILL_DIGEST_PREFIX.len() + digest.len() * 2);
    out.push_str(SKILL_DIGEST_PREFIX);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    BlobId::new(out).map_err(|err| GatewayError::Codec(format!("invalid blob digest: {err}")))
}
