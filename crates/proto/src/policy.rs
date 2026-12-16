// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, semantic-free declarative policy algebra ([`PolicyRule`], [`BotPolicyLayer`],
//! [`BotPolicy`], [`BotPolicyPatch`]) governing a specialist Bot's capability, `BeforeInfer` hook,
//! `StaticSlot`, and `Skill` visibility via strict multi-layer logical `AND` intersections.

use std::collections::BTreeMap;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::capability::{KERNEL_GROUP_NAME, is_valid_encoded_capability_name, is_valid_group_name};
use crate::hook::is_valid_hook_id;
use crate::id::SourceId;
use crate::skill::is_valid_skill_name;

/// Maximum ASCII length of a [`BotPolicy`] layer key (`1..=64` ASCII `[a-z0-9_.-]`).
pub const MAX_POLICY_LAYER_NAME_LEN: usize = 64;

/// Maximum number of named policy layers permitted on a single [`BotPolicy`].
pub const MAX_POLICY_LAYERS: usize = 32;

/// Maximum number of selectors permitted inside a single `allow` or `deny` list.
pub const MAX_POLICY_SELECTORS: usize = 256;

/// Maximum UTF-8 byte length of a [`HookSelector`] `owner` identifier.
pub const MAX_HOOK_OWNER_LEN: usize = 64;

/// Maximum UTF-8 byte length of a [`SlotSelector::Slot`] identifier.
pub const MAX_SLOT_ID_LEN: usize = 128;

/// Canonical policy layer key managed by Foreground `spawn(groups)` and `patch_bot(groups)` sugar.
pub const MOUNT_POLICY_LAYER: &str = "mount";

/// Generic pure-data allow/deny rule shared across capability, `BeforeInfer` hook, and `StaticSlot`
/// dimensions inside [`BotPolicyLayer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyRule<S> {
    /// Permit every eligible item except those matching `deny`.
    All {
        /// Selectors explicitly excluded by this layer.
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        deny: Vec<S>,
    },
    /// Least-privilege allowlist: permit ONLY items matching `allow` and NOT matching `deny`.
    /// An empty `allow` list permits zero items (see [`PolicyRule::deny_all`]).
    AllowOnly {
        /// Selectors explicitly permitted by this layer.
        #[serde(default = "Vec::new")]
        allow: Vec<S>,
        /// Selectors explicitly excluded even if matched by `allow`.
        #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
        deny: Vec<S>,
    },
}

impl<S> PolicyRule<S> {
    /// Constructs a least-privilege rule permitting zero items (`AllowOnly { allow: [], deny: [] }`).
    #[inline]
    #[must_use]
    pub const fn deny_all() -> Self {
        Self::AllowOnly {
            allow: Vec::new(),
            deny: Vec::new(),
        }
    }

    /// Evaluates this rule using a caller-supplied selector matcher predicate.
    #[must_use]
    pub fn allows(&self, matches: impl Fn(&S) -> bool) -> bool {
        match self {
            Self::All { deny } => !deny.iter().any(&matches),
            Self::AllowOnly { allow, deny } => {
                allow.iter().any(&matches) && !deny.iter().any(&matches)
            }
        }
    }

    /// Validates, normalizes, and deduplicates every selector list inside this rule.
    pub fn normalize(&self, norm: impl Fn(&S) -> Result<S, String>) -> Result<Self, String>
    where
        S: PartialEq,
    {
        match self {
            Self::All { deny } => Ok(Self::All {
                deny: normalize_selector_list(deny, &norm)?,
            }),
            Self::AllowOnly { allow, deny } => Ok(Self::AllowOnly {
                allow: normalize_selector_list(allow, &norm)?,
                deny: normalize_selector_list(deny, &norm)?,
            }),
        }
    }
}

fn normalize_selector_list<S: PartialEq>(
    raw: &[S],
    norm: &impl Fn(&S) -> Result<S, String>,
) -> Result<Vec<S>, String> {
    if raw.len() > MAX_POLICY_SELECTORS {
        return Err(format!(
            "policy rule selector list exceeds maximum of {MAX_POLICY_SELECTORS} entries"
        ));
    }
    let mut out = Vec::with_capacity(raw.len());
    for sel in raw {
        let normalized = norm(sel)?;
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

/// Pure, semantic-free coordinate matching a registered capability by exact encoded tool name,
/// capability group name, or owning extension/node [`SourceId`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum CapabilitySelector {
    /// Matches one exact encoded capability name (e.g. `"talk"`, `"node_cloud_ws__exec"`).
    Tool(String),
    /// Matches every capability inside one registered group (e.g. `"kernel"`, `"node_cloud_repo_a"`).
    Group(String),
    /// Matches every capability group owned by one extension/node [`SourceId`] (e.g. `"node:cloud"`).
    Source(SourceId),
}

impl CapabilitySelector {
    /// Returns `true` when this selector matches `(encoded_name, group_name, source_id)`.
    #[inline]
    #[must_use]
    pub fn matches(
        &self,
        encoded_name: &str,
        group_name: &str,
        source_id: Option<&SourceId>,
    ) -> bool {
        match self {
            Self::Tool(tool) => encoded_name == tool,
            Self::Group(group) => group_name == group,
            Self::Source(source) => source_id == Some(source),
        }
    }

    /// Validates and trims this selector into canonical form.
    pub fn normalize(&self) -> Result<Self, String> {
        match self {
            Self::Tool(raw) => {
                let trimmed = raw.trim();
                if !is_valid_encoded_capability_name(trimmed) {
                    return Err(format!("invalid capability tool selector '{raw}'"));
                }
                Ok(Self::Tool(trimmed.to_owned()))
            }
            Self::Group(raw) => {
                let trimmed = raw.trim();
                if trimmed != KERNEL_GROUP_NAME && !is_valid_group_name(trimmed) {
                    return Err(format!("invalid capability group selector '{raw}'"));
                }
                Ok(Self::Group(trimmed.to_owned()))
            }
            Self::Source(source) => Ok(Self::Source(source.clone())),
        }
    }
}

impl PolicyRule<CapabilitySelector> {
    /// Builds an [`PolicyRule::AllowOnly`] mounting `"kernel"` built-ins plus the given group
    /// names (deduplicated in insertion order), used by Foreground `spawn(groups)` / `patch_bot(groups)`.
    #[must_use]
    pub fn allow_groups_with_kernel<I, S>(groups: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut allow = vec![CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned())];
        for raw in groups {
            let sel = CapabilitySelector::Group(raw.into());
            if !allow.contains(&sel) {
                allow.push(sel);
            }
        }
        Self::AllowOnly {
            allow,
            deny: Vec::new(),
        }
    }
}

/// Pure, semantic-free coordinate matching a registered [`crate::hook::HookPoint::BeforeInfer`] hook
/// by exact `(owner, hook_id)` or owning identifier (`"ext:<id>"` / local owner).
///
/// Security and approval hook points (`BeforeInput`, `BeforeCapability`, `AfterCapability`) are
/// never filtered by [`BotPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum HookSelector {
    /// Matches one exact `BeforeInfer` hook registered by `(owner, hook_id)`.
    Hook {
        /// Owning local identifier or remote extension `SourceId` (e.g. `"ext:memory"`).
        owner: String,
        /// Stable `HookMeta::hook_id` within `owner` (e.g. `"rag_work"`).
        hook_id: String,
    },
    /// Matches every `BeforeInfer` hook registered by `owner` (e.g. `"ext:memory"`).
    Owner(String),
}

impl HookSelector {
    /// Returns `true` when this selector matches `(owner, hook_id)`.
    #[inline]
    #[must_use]
    pub fn matches(&self, owner: &str, hook_id: &str) -> bool {
        match self {
            Self::Hook {
                owner: expected_owner,
                hook_id: expected_hook_id,
            } => owner == expected_owner && hook_id == expected_hook_id,
            Self::Owner(expected_owner) => owner == expected_owner,
        }
    }

    /// Validates and trims this selector into canonical form.
    pub fn normalize(&self) -> Result<Self, String> {
        match self {
            Self::Hook { owner, hook_id } => {
                let clean_owner = normalize_hook_owner(owner)?;
                let clean_hook_id = hook_id.trim();
                if !is_valid_hook_id(clean_hook_id) {
                    return Err(format!("invalid hook selector hook_id '{hook_id}'"));
                }
                Ok(Self::Hook {
                    owner: clean_owner,
                    hook_id: clean_hook_id.to_owned(),
                })
            }
            Self::Owner(owner) => Ok(Self::Owner(normalize_hook_owner(owner)?)),
        }
    }
}

fn normalize_hook_owner(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_HOOK_OWNER_LEN
        || trimmed.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(format!("invalid hook selector owner '{raw}'"));
    }
    Ok(trimmed.to_owned())
}

/// Pure, semantic-free coordinate matching a [`crate::runtime::StaticSlot`] by exact `slot_id`
/// or owning extension [`SourceId`] (`"ext:<id>"` matching `"ext:<id>:"` prefixed slots).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SlotSelector {
    /// Matches one exact `StaticSlot::slot_id` (e.g. `"public_bio"`, `"ext:memory:profile"`).
    Slot(String),
    /// Matches every extension-scoped `StaticSlot` whose `slot_id` starts with `"{source}:"`.
    Source(SourceId),
}

impl SlotSelector {
    /// Returns `true` when this selector matches `slot_id`.
    #[inline]
    #[must_use]
    pub fn matches(&self, slot_id: &str) -> bool {
        match self {
            Self::Slot(expected) => slot_id == expected,
            Self::Source(source) => slot_id
                .strip_prefix(source.as_str())
                .is_some_and(|rest| rest.starts_with(':')),
        }
    }

    /// Validates and trims this selector into canonical form.
    pub fn normalize(&self) -> Result<Self, String> {
        match self {
            Self::Slot(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.len() > MAX_SLOT_ID_LEN {
                    return Err(format!("invalid static slot selector '{raw}'"));
                }
                Ok(Self::Slot(trimmed.to_owned()))
            }
            Self::Source(source) => Ok(Self::Source(source.clone())),
        }
    }
}

/// Pure, semantic-free coordinate matching a [`crate::skill::SkillRecord`] by exact skill name
/// or owning [`SourceId`] (e.g. `"ext:mcp"` for remote MCP SEP-2640 skills).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SkillSelector {
    /// Matches one exact skill identifier (e.g. `"pdf-report"`, `"aws-cdk"`).
    Skill(String),
    /// Matches every skill registered by one owning [`SourceId`] (e.g. `"ext:mcp"`).
    Source(SourceId),
}

impl SkillSelector {
    /// Returns `true` when this selector matches `(name, source_id)`.
    #[inline]
    #[must_use]
    pub fn matches(&self, name: &str, source_id: Option<&SourceId>) -> bool {
        match self {
            Self::Skill(expected) => name == expected,
            Self::Source(source) => source_id == Some(source),
        }
    }

    /// Validates and trims this selector into canonical form.
    pub fn normalize(&self) -> Result<Self, String> {
        match self {
            Self::Skill(raw) => {
                let trimmed = raw.trim();
                if !is_valid_skill_name(trimmed) {
                    return Err(format!("invalid skill selector name '{raw}'"));
                }
                Ok(Self::Skill(trimmed.to_owned()))
            }
            Self::Source(source) => Ok(Self::Source(source.clone())),
        }
    }
}

impl PolicyRule<SkillSelector> {
    /// Builds an `AllowOnly` rule permitting the specified deduplicated skill names.
    #[must_use]
    pub fn allow_skills<I, S>(skills: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut allow = Vec::new();
        for skill in skills {
            let candidate = SkillSelector::Skill(skill.into());
            if !allow.contains(&candidate) {
                allow.push(candidate);
            }
        }
        Self::AllowOnly {
            allow,
            deny: Vec::new(),
        }
    }
}

/// Single named policy layer inside [`BotPolicy::layers`].
///
/// Any omitted (`None`) dimension applies no restriction from this layer (logical `AND` identity).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotPolicyLayer {
    /// Optional capability filter evaluated on top of `AgentExposure::allows_bot()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<PolicyRule<CapabilitySelector>>,
    /// Optional `Zone 3A` [`crate::hook::HookPoint::BeforeInfer`] hook filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_infer_hooks: Option<PolicyRule<HookSelector>>,
    /// Optional `Zone B0D` [`crate::runtime::StaticSlot`] filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_slots: Option<PolicyRule<SlotSelector>>,
    /// Optional `Zone B0C` and runtime [`crate::skill::SkillRecord`] filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<PolicyRule<SkillSelector>>,
}

impl BotPolicyLayer {
    /// Constructs a canonical `"mount"` layer permitting `"kernel"` built-ins plus `groups`,
    /// leaving `before_infer_hooks`, `static_slots`, and `skills` unrestricted by this layer.
    #[must_use]
    pub fn mount_groups<I, S>(groups: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            capabilities: Some(PolicyRule::allow_groups_with_kernel(groups)),
            before_infer_hooks: None,
            static_slots: None,
            skills: None,
        }
    }

    /// Returns `true` when all four filter dimensions are unrestricted (`None`).
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.capabilities.is_none()
            && self.before_infer_hooks.is_none()
            && self.static_slots.is_none()
            && self.skills.is_none()
    }

    /// Validates and normalizes every present rule inside this layer.
    pub fn normalize(&self) -> Result<Self, String> {
        Ok(Self {
            capabilities: self
                .capabilities
                .as_ref()
                .map(|r| r.normalize(CapabilitySelector::normalize))
                .transpose()?,
            before_infer_hooks: self
                .before_infer_hooks
                .as_ref()
                .map(|r| r.normalize(HookSelector::normalize))
                .transpose()?,
            static_slots: self
                .static_slots
                .as_ref()
                .map(|r| r.normalize(SlotSelector::normalize))
                .transpose()?,
            skills: self
                .skills
                .as_ref()
                .map(|r| r.normalize(SkillSelector::normalize))
                .transpose()?,
        })
    }
}

/// Pure, semantic-free isolation and context/capability scoping policy persisted on each
/// [`crate::store::BotRecord`].
///
/// Defaults mirror an unrestricted internal specialist Bot (empty `layers`, `in_roster = true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotPolicy {
    /// Named declarative filter layers evaluated as strict logical `AND` intersections across
    /// capabilities, `BeforeInfer` hooks, and `StaticSlot`s. Empty map inherits everything.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layers: BTreeMap<String, BotPolicyLayer>,
    /// Whether this Bot appears in Foreground's 64-slot `Zone 3B` live roster (`true` default).
    /// Non-roster Bots (`false`) remain queryable via `bot.query`/`bot.get` and do not send
    /// automatic failure alerts to Foreground.
    #[serde(default = "default_true")]
    pub in_roster: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for BotPolicy {
    fn default() -> Self {
        Self {
            layers: BTreeMap::new(),
            in_roster: true,
        }
    }
}

impl BotPolicy {
    /// Returns `true` when no layer restricts the `allows_bot()` capability pool.
    #[inline]
    #[must_use]
    pub fn is_unrestricted_capabilities(&self) -> bool {
        self.layers
            .values()
            .all(|layer| layer.capabilities.is_none())
    }

    /// Returns `true` when no layer restricts `StaticSlot` inheritance.
    #[inline]
    #[must_use]
    pub fn is_unrestricted_static_slots(&self) -> bool {
        self.layers
            .values()
            .all(|layer| layer.static_slots.is_none())
    }

    /// Returns `true` when no layer restricts `Skill` visibility.
    #[inline]
    #[must_use]
    pub fn is_unrestricted_skills(&self) -> bool {
        self.layers.values().all(|layer| layer.skills.is_none())
    }

    /// Returns `true` when every configured layer permits capability `(encoded_name, group_name, source_id)`.
    #[must_use]
    pub fn allows_capability(
        &self,
        encoded_name: &str,
        group_name: &str,
        source_id: Option<&SourceId>,
    ) -> bool {
        self.layers.values().all(|layer| {
            layer.capabilities.as_ref().is_none_or(|rule| {
                rule.allows(|sel| sel.matches(encoded_name, group_name, source_id))
            })
        })
    }

    /// Returns `true` when every configured layer permits `BeforeInfer` hook `(owner, hook_id)`.
    #[must_use]
    pub fn allows_before_infer_hook(&self, owner: &str, hook_id: &str) -> bool {
        self.layers.values().all(|layer| {
            layer
                .before_infer_hooks
                .as_ref()
                .is_none_or(|rule| rule.allows(|sel| sel.matches(owner, hook_id)))
        })
    }

    /// Returns `true` when every configured layer permits static prompt slot `slot_id`.
    #[must_use]
    pub fn allows_static_slot(&self, slot_id: &str) -> bool {
        self.layers.values().all(|layer| {
            layer
                .static_slots
                .as_ref()
                .is_none_or(|rule| rule.allows(|sel| sel.matches(slot_id)))
        })
    }

    /// Returns `true` when every configured layer permits skill `(name, source_id)`.
    #[must_use]
    pub fn allows_skill(&self, name: &str, source_id: Option<&SourceId>) -> bool {
        self.layers.values().all(|layer| {
            layer
                .skills
                .as_ref()
                .is_none_or(|rule| rule.allows(|sel| sel.matches(name, source_id)))
        })
    }

    /// Projects this policy's effective capability-group mount scope independently of non-capability
    /// dimensions (hooks, slots, skills).
    #[must_use]
    pub fn mounted_groups_summary(&self) -> MountedScope {
        let mut cap_layers = self
            .layers
            .iter()
            .filter_map(|(name, layer)| layer.capabilities.as_ref().map(|rule| (name, rule)));
        let Some((first_name, first_rule)) = cap_layers.next() else {
            return MountedScope::All;
        };
        if cap_layers.next().is_some() || first_name != MOUNT_POLICY_LAYER {
            return MountedScope::CustomPolicy;
        }
        match first_rule {
            PolicyRule::All { deny } => {
                if deny.is_empty() {
                    return MountedScope::All;
                }
                let mut excluded = Vec::with_capacity(deny.len());
                for sel in deny {
                    match sel {
                        CapabilitySelector::Group(g) if g != KERNEL_GROUP_NAME => {
                            excluded.push(g.clone());
                        }
                        _ => return MountedScope::CustomPolicy,
                    }
                }
                MountedScope::AllExcept(excluded)
            }
            PolicyRule::AllowOnly { allow, deny } if deny.is_empty() => {
                let mut groups = Vec::with_capacity(allow.len());
                for sel in allow {
                    match sel {
                        CapabilitySelector::Group(g) if g == KERNEL_GROUP_NAME => {}
                        CapabilitySelector::Group(g) => groups.push(g.clone()),
                        _ => return MountedScope::CustomPolicy,
                    }
                }
                MountedScope::AllowList(groups)
            }
            PolicyRule::AllowOnly { .. } => MountedScope::CustomPolicy,
        }
    }

    /// Projects this policy's effective skill mount scope independently of non-skill dimensions
    /// (capabilities, hooks, slots).
    #[must_use]
    pub fn mounted_skills_summary(&self) -> MountedScope {
        let mut skill_layers = self
            .layers
            .iter()
            .filter_map(|(name, layer)| layer.skills.as_ref().map(|rule| (name, rule)));
        let Some((first_name, first_rule)) = skill_layers.next() else {
            return MountedScope::All;
        };
        if skill_layers.next().is_some() || first_name != MOUNT_POLICY_LAYER {
            return MountedScope::CustomPolicy;
        }
        match first_rule {
            PolicyRule::All { deny } => {
                if deny.is_empty() {
                    return MountedScope::All;
                }
                let mut excluded = Vec::with_capacity(deny.len());
                for sel in deny {
                    match sel {
                        SkillSelector::Skill(s) => excluded.push(s.clone()),
                        SkillSelector::Source(_) => return MountedScope::CustomPolicy,
                    }
                }
                MountedScope::AllExcept(excluded)
            }
            PolicyRule::AllowOnly { allow, deny } if deny.is_empty() => {
                let mut skills = Vec::with_capacity(allow.len());
                for sel in allow {
                    match sel {
                        SkillSelector::Skill(s) => skills.push(s.clone()),
                        SkillSelector::Source(_) => return MountedScope::CustomPolicy,
                    }
                }
                MountedScope::AllowList(skills)
            }
            PolicyRule::AllowOnly { .. } => MountedScope::CustomPolicy,
        }
    }

    /// Validates, normalizes, and folds empty layers out of this policy.
    pub fn normalize(&self) -> Result<Self, String> {
        let mut normalized_layers = BTreeMap::new();
        for (layer_name, layer) in &self.layers {
            if !is_valid_policy_layer_name(layer_name) {
                return Err(format!("invalid bot policy layer name '{layer_name}'"));
            }
            let normalized = layer.normalize()?;
            if !normalized.is_empty() {
                normalized_layers.insert(layer_name.clone(), normalized);
            }
        }
        if normalized_layers.len() > MAX_POLICY_LAYERS {
            return Err(format!(
                "bot policy exceeds maximum of {MAX_POLICY_LAYERS} policy layers"
            ));
        }
        Ok(Self {
            layers: normalized_layers,
            in_roster: self.in_roster,
        })
    }

    /// Applies `patch` in-place, atomically replacing `Some(non_empty)` layers, removing `None`
    /// or empty layers, and updating `in_roster`.
    pub fn apply_patch(&mut self, patch: &BotPolicyPatch) {
        for (layer_name, maybe_layer) in &patch.layers {
            match maybe_layer {
                Some(layer) if !layer.is_empty() => {
                    self.layers.insert(layer_name.clone(), layer.clone());
                }
                Some(_) | None => {
                    self.layers.remove(layer_name);
                }
            }
        }
        if let Some(v) = patch.in_roster {
            self.in_roster = v;
        }
    }
}

/// Partial update applied to a Bot's [`BotPolicy`] via `bot.patch` or `patch_bot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotPolicyPatch {
    /// Named policy layers to upsert (`Some(layer)`) or remove (`None` / JSON `null`, or empty layer `{}`).
    /// Unmentioned layer keys remain untouched.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layers: BTreeMap<String, Option<BotPolicyLayer>>,
    /// Optional update to [`BotPolicy::in_roster`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_roster: Option<bool>,
}

impl BotPolicyPatch {
    /// Returns `true` when no layer or flag is modified.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty() && self.in_roster.is_none()
    }

    /// Validates and normalizes every layer name and rule present in this patch, folding empty
    /// `Some(BotPolicyLayer::default())` layers into `None` (removal).
    pub fn normalize(&self) -> Result<Self, String> {
        let mut normalized_layers = BTreeMap::new();
        for (layer_name, maybe_layer) in &self.layers {
            if !is_valid_policy_layer_name(layer_name) {
                return Err(format!("invalid bot policy layer name '{layer_name}'"));
            }
            let normalized = match maybe_layer {
                None => None,
                Some(layer) => {
                    let clean = layer.normalize()?;
                    (!clean.is_empty()).then_some(clean)
                }
            };
            normalized_layers.insert(layer_name.clone(), normalized);
        }
        Ok(Self {
            layers: normalized_layers,
            in_roster: self.in_roster,
        })
    }
}

/// Validates a [`BotPolicy`] layer key (`1..=64` ASCII `[a-z0-9_.-]`).
#[inline]
#[must_use]
pub fn is_valid_policy_layer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_POLICY_LAYER_NAME_LEN
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Compact projection of one Bot policy mount dimension (capability groups or skills).
///
/// Wire JSON representation:
/// - `All` -> `"all"`
/// - `AllowList(items)` -> `["item_1", ...]`
/// - `AllExcept(denied)` -> `{"except": ["item_1", ...]}`
/// - `CustomPolicy` -> `"custom_policy"`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum MountedScope {
    /// All eligible groups or skills permitted (no layer restricts this dimension).
    #[default]
    All,
    /// Explicit `"mount"` layer allowlist (excluding the always-included `"kernel"` group).
    AllowList(Vec<String>),
    /// Unrestricted `"mount"` rule excluding specific groups or skills (`All { deny }`).
    AllExcept(Vec<String>),
    /// Multi-layer, mixed allow+deny, or tool/source-level custom policy.
    CustomPolicy,
}

impl Serialize for MountedScope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => serializer.serialize_str("all"),
            Self::AllowList(items) => items.serialize(serializer),
            Self::AllExcept(denied) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("except", denied)?;
                map.end()
            }
            Self::CustomPolicy => serializer.serialize_str("custom_policy"),
        }
    }
}

impl<'de> Deserialize<'de> for MountedScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MountedScopeVisitor;

        impl<'de> Visitor<'de> for MountedScopeVisitor {
            type Value = MountedScope;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    r#""all", "custom_policy", a string array of names, or {"except": [...]}"#,
                )
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v {
                    "all" => Ok(MountedScope::All),
                    "custom_policy" => Ok(MountedScope::CustomPolicy),
                    other => Err(E::unknown_variant(other, &["all", "custom_policy"])),
                }
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<String>()? {
                    items.push(item);
                }
                Ok(MountedScope::AllowList(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut except: Option<Vec<String>> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "except" {
                        if except.is_some() {
                            return Err(serde::de::Error::duplicate_field("except"));
                        }
                        except = Some(map.next_value()?);
                    } else {
                        return Err(serde::de::Error::unknown_field(&key, &["except"]));
                    }
                }
                let denied = except.ok_or_else(|| serde::de::Error::missing_field("except"))?;
                Ok(MountedScope::AllExcept(denied))
            }
        }

        deserializer.deserialize_any(MountedScopeVisitor)
    }
}
