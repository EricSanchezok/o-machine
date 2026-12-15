// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-snapshot static [`TurnSurface`] resolved once at the start of every Foreground or `Bot`
//! turn to drive both `Context.system` composition and `TurnDeps.capability_specs`.

use std::collections::BTreeMap;
use std::sync::Arc;

use proto::capability::{CapabilitySpec, GroupClaim, GroupInstructions, decode_capability_name};
use proto::control::{SurfaceCapabilitySummary, SurfaceSlotSummary};
use proto::policy::BotPolicy;
use proto::runtime::StaticSlot;
use proto::skill::SkillSummary;

use crate::capability::CapabilityRegistry;
use crate::oracle::{ModelSpec, Oracle};
use crate::runtime::LiveConfigSnapshot;
use crate::skill::SkillRegistry;

/// Complete static turn surface snapshotted once before building `Context` and `TurnDeps`.
///
/// Guarantees that the actor's static system prompt (`Context.system`) and callable declaration
/// list (`InferRequest.capabilities`) are always derived from the exact same point-in-time view of
/// mounted capabilities, skills, and static prompt slots.
#[derive(Debug, Clone)]
pub(crate) struct TurnSurface {
    /// Sorted encoded `Direct` capability specifications mounted for this actor (`TurnDeps.capability_specs`).
    pub(crate) capabilities: Arc<[CapabilitySpec]>,
    /// Sorted encoded `CliOnly` capability specifications mounted for this actor (`om-call` only).
    pub(crate) cli_capabilities: Arc<[CapabilitySpec]>,
    /// Sorted group instructions for every group with >= 1 mounted capability on this actor.
    pub(crate) group_instructions: Arc<[GroupInstructions]>,
    /// Foreground-only: Bot-delegatable capability group claims (empty for Bots).
    pub(crate) bot_claims: Arc<[GroupClaim]>,
    /// Foreground-only: sorted CNF requirement clauses for Bot-delegatable capability groups
    /// declaring `requires` prerequisites.
    pub(crate) group_required_groups: Arc<BTreeMap<String, Vec<Vec<String>>>>,
    /// Sorted skill summaries visible to this actor.
    pub(crate) skills: Vec<SkillSummary>,
    /// Foreground-only: sorted CNF requirement clauses (each clause is the sorted alternative
    /// groups satisfying one `InterfaceRequirement`) so Foreground passes one group per clause
    /// in `spawn` / `patch_bot` `groups`.
    pub(crate) skill_required_groups: BTreeMap<String, Vec<Vec<String>>>,
    /// Foreground-only: configured failover model route aliases and primary specs (empty for Bots).
    pub(crate) model_routes: Vec<(String, Option<ModelSpec>)>,
    /// Exposure- and policy-filtered static prompt slots for this actor.
    pub(crate) static_slots: Vec<StaticSlot>,
    /// Maximum aggregate UTF-8 byte budget for static prompt slots.
    pub(crate) max_static_bytes: usize,
}

impl TurnSurface {
    /// Captures Foreground's complete static turn surface in one pass.
    #[must_use]
    pub(crate) fn for_foreground(
        capabilities: &CapabilityRegistry,
        skills: &SkillRegistry,
        oracle: &dyn Oracle,
        cfg: &LiveConfigSnapshot,
    ) -> Self {
        let cap_surface = capabilities.foreground_surface();
        let model_routes = oracle
            .route_aliases()
            .into_iter()
            .map(|alias| {
                let spec = oracle.model(&alias);
                (alias, spec)
            })
            .collect();
        let static_slots = cfg
            .static_slots
            .iter()
            .filter(|slot| slot.exposure.allows_foreground())
            .cloned()
            .collect();
        let visible_skills: Vec<SkillSummary> = skills
            .list_summaries()
            .iter()
            .filter(|skill| cap_surface.supports_bot_requirements(&skill.requires))
            .cloned()
            .collect();
        let mut skill_required_groups = BTreeMap::new();
        for skill in &visible_skills {
            if !skill.requires.is_empty() {
                let groups = cap_surface.bot_groups_for_requirements(&skill.requires);
                if !groups.is_empty() {
                    skill_required_groups.insert(skill.name.clone(), groups);
                }
            }
        }
        Self {
            skills: visible_skills,
            skill_required_groups,
            capabilities: cap_surface.capabilities,
            cli_capabilities: cap_surface.cli_capabilities,
            group_instructions: cap_surface.group_instructions,
            bot_claims: cap_surface.bot_claims,
            group_required_groups: cap_surface.group_required_groups,
            model_routes,
            static_slots,
            max_static_bytes: cfg.max_static_slot_bytes,
        }
    }

    /// Captures a specialist `Bot`'s policy-filtered static turn surface in one pass.
    #[must_use]
    pub(crate) fn for_bot(
        policy: &BotPolicy,
        capabilities: &CapabilityRegistry,
        skills: &SkillRegistry,
        cfg: &LiveConfigSnapshot,
    ) -> Self {
        let cap_surface = capabilities.bot_surface_for(policy);
        let unrestricted_slots = policy.is_unrestricted_static_slots();
        let static_slots = cfg
            .static_slots
            .iter()
            .filter(|slot| {
                slot.exposure.allows_bot()
                    && (unrestricted_slots || policy.allows_static_slot(&slot.slot_id))
            })
            .cloned()
            .collect();
        Self {
            skills: skills
                .summaries_for_policy(Some(policy))
                .into_iter()
                .filter(|skill| cap_surface.supports(&skill.requires))
                .collect(),
            skill_required_groups: BTreeMap::new(),
            capabilities: cap_surface.capabilities,
            cli_capabilities: cap_surface.cli_capabilities,
            group_instructions: cap_surface.group_instructions,
            bot_claims: cap_surface.bot_claims,
            group_required_groups: cap_surface.group_required_groups,
            model_routes: Vec::new(),
            static_slots,
            max_static_bytes: cfg.max_static_slot_bytes,
        }
    }

    /// Returns `true` when `encoded_name` is mounted in `self.capabilities` (`O(log N)`).
    #[inline]
    #[must_use]
    pub(crate) fn has_capability(&self, encoded_name: &str) -> bool {
        self.capabilities
            .binary_search_by(|spec| spec.name.as_str().cmp(encoded_name))
            .is_ok()
    }

    /// Returns `true` when at least one capability belonging to `group` is mounted directly on
    /// this actor.
    #[must_use]
    pub(crate) fn has_group(&self, group: &str) -> bool {
        self.capabilities
            .iter()
            .any(|spec| decode_capability_name(&spec.name).0 == group)
    }

    /// Projects mounted direct capabilities into concise Control Plane reflection summaries.
    #[must_use]
    pub(crate) fn summarize_capabilities(&self) -> Vec<SurfaceCapabilitySummary> {
        summarize_spec_slice(&self.capabilities)
    }

    /// Projects mounted `CliOnly` capabilities into concise Control Plane reflection summaries.
    #[must_use]
    pub(crate) fn summarize_cli_capabilities(&self) -> Vec<SurfaceCapabilitySummary> {
        summarize_spec_slice(&self.cli_capabilities)
    }

    /// Projects active static prompt slots into concise Control Plane reflection summaries.
    #[must_use]
    pub(crate) fn summarize_slots(&self) -> Vec<SurfaceSlotSummary> {
        self.static_slots
            .iter()
            .map(|slot| SurfaceSlotSummary {
                slot_id: slot.slot_id.clone(),
                exposure: slot.exposure,
                bytes: slot.content.trim().len(),
            })
            .collect()
    }
}

fn summarize_spec_slice(specs: &[CapabilitySpec]) -> Vec<SurfaceCapabilitySummary> {
    specs
        .iter()
        .map(|spec| SurfaceCapabilitySummary {
            name: spec.name.clone(),
            group: decode_capability_name(&spec.name).0.to_owned(),
            description: spec.description.clone(),
        })
        .collect()
}
