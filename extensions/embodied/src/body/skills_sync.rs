// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Dynamic per-Body `CapabilityGroup` construction, transport validation, and remote `Skill`
//! synchronization with disconnect grace preservation.

use std::collections::BTreeMap;

use proto::capability::{AgentExposure, CapabilityGroup};
use proto::skill::{RemoteSkillSpec, SKILL_ENTRY_FILE, SkillPutFile};
use tracing::{info, warn};

use crate::body::registry::{BodyRegistry, CachedBodySkills};
use crate::contract::{
    BodyHandshake, BodyTransportSpec, EmbodiedError, Result, sanitize_untrusted_text,
};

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
        handshake: &BodyHandshake,
    ) -> bool {
        if handshake.skills.is_empty() {
            return self.cached_skills.lock().await.remove(body_id).is_some();
        }
        let mut uploaded = Vec::with_capacity(handshake.skills.len());
        for skill in &handshake.skills {
            match self
                .host
                .upload_skill_blob(&skill.content, SKILL_ENTRY_FILE)
                .await
            {
                Ok(blob_id) => {
                    uploaded.push(RemoteSkillSpec {
                        name: skill.name.clone(),
                        description: skill.description.clone(),
                        files: vec![SkillPutFile {
                            path: SKILL_ENTRY_FILE.to_owned(),
                            blob_id,
                            executable: false,
                        }],
                        requires: skill.requires.clone(),
                    });
                }
                Err(err) => {
                    warn!(
                        body_id = %body_id,
                        skill = %skill.name,
                        error = %err,
                        "failed to upload Body remote skill blob"
                    );
                }
            }
        }
        let mut cache = self.cached_skills.lock().await;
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

pub(super) fn build_dynamic_body_group(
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
    let instructions = format!(
        "These actions affect '{body_id}' directly. Use them only while you control the body and it is unlocked. Ongoing activity may resume after a single action."
    );
    CapabilityGroup {
        name: raw_group_name.to_owned(),
        exposure: AgentExposure::Bot,
        interface: handshake.domain_interface.clone(),
        claim: Some(claim),
        instructions: Some(instructions),
        entries: handshake.domain_tools.clone(),
    }
}

pub(super) fn validate_transport_spec(transport: &BodyTransportSpec) -> Result<()> {
    match transport {
        BodyTransportSpec::ReverseWs => Ok(()),
        BodyTransportSpec::Stdio { command, .. } => {
            if command.trim().is_empty() {
                return Err(EmbodiedError::InvalidArgument(
                    "stdio transport requires non-empty command".to_owned(),
                ));
            }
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
