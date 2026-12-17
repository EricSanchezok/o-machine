// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dynamic per-Body `CapabilityGroup` construction, transport validation, and remote `Skill`
//! synchronization with disconnect grace preservation.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use proto::SourceId;
use proto::capability::{AgentExposure, CapabilityGroup, encode_remote_capability_name};
use proto::skill::{RemoteSkillSpec, SKILL_ENTRY_FILE, SkillPutFile};
use serde_json::Value;
use tracing::{info, warn};

use crate::body::registry::{BodyRegistry, CachedBodySkills};
use crate::contract::{
    BodyHandshake, BodyTransportSpec, DEFAULT_EMBODIED_GROUP, EmbodiedError, Result, TOOL_OBSERVE,
    TOOL_SET_DIRECTIVE, effective_body_group_requires, sanitize_untrusted_text, validate_env_map,
};

const MAX_DYNAMIC_INSTRUCTIONS_BYTES: usize = 1_536;

impl BodyRegistry {
    /// Returns all currently cached [`RemoteSkillSpec`] trees across connected or grace-retained Bodies.
    pub(crate) async fn all_remote_skills(&self) -> Vec<RemoteSkillSpec> {
        // Skill names are unique across the extension. Multiple instances of
        // one Body share a manual. Never publish an ambiguous manual.
        let cache = self.cached_skills.lock().await;
        let mut manuals = BTreeMap::new();
        for entry in cache.values() {
            for skill in &entry.skills {
                let slot = manuals.entry(&skill.name).or_insert(Some(skill));
                if slot.is_some_and(|previous| previous != skill) {
                    warn!(skill = %skill.name, "conflicting Body manuals omitted");
                    *slot = None;
                }
            }
        }
        manuals.into_values().flatten().cloned().collect()
    }

    pub(super) async fn refresh_body_skills(
        &self,
        body_id: &str,
        connection_id: u64,
        handshake: &BodyHandshake,
    ) -> bool {
        if handshake.skills.is_empty() {
            if !self.is_enabled(body_id) || !self.is_current_connection(body_id, connection_id) {
                return false;
            }
            return self.cached_skills.lock().await.remove(body_id).is_some();
        }
        let mut uploaded = Vec::with_capacity(handshake.skills.len());
        for skill in &handshake.skills {
            let mut entries_to_upload: Vec<(&str, &str, bool)> =
                Vec::with_capacity(skill.files.len() + 1);
            if !skill.content.trim().is_empty() {
                entries_to_upload.push((SKILL_ENTRY_FILE, skill.content.as_str(), false));
            }
            for file in &skill.files {
                entries_to_upload.push((
                    file.path.as_str(),
                    file.content.as_str(),
                    file.executable,
                ));
            }

            let mut put_files = Vec::with_capacity(entries_to_upload.len());
            let mut failed = false;
            for (path, content, executable) in entries_to_upload {
                match self.host.upload_skill_blob(content, path).await {
                    Ok(blob_id) => {
                        put_files.push(SkillPutFile {
                            path: path.to_owned(),
                            blob_id,
                            executable,
                        });
                    }
                    Err(err) => {
                        warn!(
                            body_id = %body_id,
                            skill = %skill.name,
                            path = %path,
                            error = %err,
                            "failed to upload Body remote skill file; skipping entire skill"
                        );
                        failed = true;
                        break;
                    }
                }
            }
            if failed || put_files.is_empty() {
                continue;
            }
            // Kernel remote skill contract requires strictly lexicographical `files` ordering.
            put_files.sort_by(|a, b| a.path.cmp(&b.path));
            uploaded.push(RemoteSkillSpec {
                name: skill.name.clone(),
                description: skill.description.clone(),
                files: put_files,
                requires: skill.requires.clone(),
            });
        }
        let mut cache = self.cached_skills.lock().await;
        if !self.is_enabled(body_id) || !self.is_current_connection(body_id, connection_id) {
            return false;
        }
        let changed = cache
            .get(body_id)
            .is_none_or(|prev| prev.skills != uploaded);
        if uploaded.is_empty() {
            cache.remove(body_id);
        } else {
            cache.insert(
                body_id.to_owned(),
                CachedBodySkills {
                    skills: uploaded,
                    grace_expires_at_ms: None,
                },
            );
        }
        changed
    }

    pub(super) async fn mark_body_skills_grace(&self, body_id: &str, deadline_ms: i64) {
        let mut cache = self.cached_skills.lock().await;
        if let Some(entry) = cache.get_mut(body_id) {
            entry.grace_expires_at_ms = Some(deadline_ms);
        }
    }

    pub(super) async fn clear_body_skills(&self, body_id: &str) -> bool {
        self.cached_skills.lock().await.remove(body_id).is_some()
    }

    pub(super) async fn sweep_expired_skill_grace(&self, now_ms: i64) -> bool {
        let mut cache = self.cached_skills.lock().await;
        let expired: Vec<String> = cache
            .iter()
            .filter_map(|(body_id, entry)| {
                entry
                    .grace_expires_at_ms
                    .filter(|&deadline| now_ms >= deadline)
                    .map(|_| body_id.clone())
            })
            .collect();
        let mut changed = false;
        for body_id in expired {
            if cache.remove(&body_id).is_some() {
                info!(body_id = %body_id, "disconnect grace window expired; unmounted Body remote skills");
                changed = true;
            }
        }
        changed
    }
}

fn summarize_schema_type(prop: &Value) -> String {
    if let Some(c) = prop.get("const") {
        return c.to_string();
    }
    if let Some(arr) = prop.get("enum").and_then(Value::as_array) {
        let vals: Vec<String> = arr
            .iter()
            .take(8)
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !vals.is_empty() {
            let suffix = if arr.len() > 8 { "|..." } else { "" };
            return format!("{}{suffix}", vals.join("|"));
        }
    }
    let kind = prop.get("type").and_then(Value::as_str).unwrap_or("value");
    match kind {
        "object" => {
            if let Some(sub) = prop.get("properties").and_then(Value::as_object) {
                let keys: Vec<&str> = sub.keys().map(String::as_str).collect();
                if !keys.is_empty() {
                    return format!("{{{}}}", keys.join(","));
                }
            }
            "object".to_owned()
        }
        "array" => prop.get("items").map_or_else(
            || "array".to_owned(),
            |i| format!("{}[]", summarize_schema_type(i)),
        ),
        other => other.to_owned(),
    }
}

fn summarize_directive_params_for_instructions(schema: &Value) -> Option<String> {
    let props = schema.get("properties").and_then(Value::as_object)?;
    if props.is_empty() {
        return None;
    }
    let mut entries = Vec::with_capacity(props.len());
    for (key, prop) in props {
        entries.push(format!("{key}: {}", summarize_schema_type(prop)));
    }
    Some(entries.join("; "))
}

pub(super) fn build_dynamic_body_group(
    source_id: &SourceId,
    body_id: &str,
    raw_group_name: &str,
    handshake: &BodyHandshake,
) -> CapabilityGroup {
    let safe_display = sanitize_untrusted_text(&handshake.display_name, 120);
    let safe_desc = handshake
        .description
        .as_deref()
        .map(|d| sanitize_untrusted_text(d, 240));
    let claim = match safe_desc {
        Some(desc) if !desc.is_empty() => {
            format!("Actions for body '{body_id}' ({safe_display}): {desc}")
        }
        _ => format!(
            "Actions for body '{body_id}' ({safe_display}; {} tools)",
            handshake.domain_tools.len()
        ),
    };
    let observe_tool =
        encode_remote_capability_name(source_id, DEFAULT_EMBODIED_GROUP, TOOL_OBSERVE);
    let directive_tool =
        encode_remote_capability_name(source_id, DEFAULT_EMBODIED_GROUP, TOOL_SET_DIRECTIVE);
    let mut instructions = format!(
        "Actions for body '{body_id}'. Use them only while you control the body and it is unlocked. Ongoing autonomous work resumes after an actuating action."
    );
    if !handshake.media_streams.is_empty() {
        let streams: Vec<String> = handshake
            .media_streams
            .iter()
            .map(|s| sanitize_untrusted_text(&s.stream_id, 48))
            .collect();
        let _ = write!(
            instructions,
            "\nVisual streams for `{observe_tool}(include_media=true, stream_ids=[...])`: {}.",
            streams.join(", ")
        );
    }
    if let Some(schema) = handshake.directive_params_schema.as_ref()
        && let Some(param_summary) = summarize_directive_params_for_instructions(schema)
    {
        let budget = MAX_DYNAMIC_INSTRUCTIONS_BYTES.saturating_sub(instructions.len() + 64);
        if budget >= 64 {
            let safe_params = sanitize_untrusted_text(&param_summary, budget);
            let _ = write!(
                instructions,
                "\nOptional `{directive_tool}` params keys: {safe_params}."
            );
        }
    }
    let requires = effective_body_group_requires(handshake);
    CapabilityGroup {
        name: raw_group_name.to_owned(),
        exposure: AgentExposure::Bot,
        interface: handshake.domain_interface.clone(),
        claim: Some(claim),
        instructions: Some(instructions),
        entries: handshake.domain_tools.clone(),
        requires,
    }
}

pub(super) fn validate_transport_spec(transport: &BodyTransportSpec) -> Result<()> {
    match transport {
        BodyTransportSpec::ReverseWs => Ok(()),
        BodyTransportSpec::Stdio { command, env, .. } => {
            if command.trim().is_empty() {
                return Err(EmbodiedError::InvalidArgument(
                    "stdio transport requires non-empty command".to_owned(),
                ));
            }
            validate_env_map(env)?;
            Ok(())
        }
        BodyTransportSpec::ForwardWs { url } => {
            let trimmed = url.trim();
            if !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://")) {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "forward_ws transport url '{url}' must start with ws:// or wss://"
                )));
            }
            Ok(())
        }
    }
}
