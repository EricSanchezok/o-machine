// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability group declarations (`CapabilityGroup`), exposure gates, collision-free `<group>__<tool>`
//! encoding, and structured `CapabilityCall` contracts aligned 1:1 with MCP `2025-11-25`.

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::id::SourceId;

/// Reserved group name for kernel built-in capabilities (`spawn`, `talk`, `stop`, `close`, `query_bots`, `send`, `read_blob`).
pub const KERNEL_GROUP_NAME: &str = "kernel";

/// Maximum length of a `CapabilityGroup::name` (`<= 30` so `<group>__<tool>` never exceeds `64` chars).
pub const MAX_GROUP_NAME_LEN: usize = 30;

/// Maximum length of a `CapabilitySpec::name` (`<= 32` so `<group>__<name>` never exceeds `64` chars).
pub const MAX_CAPABILITY_NAME_LEN: usize = 32;

/// Maximum ASCII length of a [`crate::store::BotPolicy`] layer key (`1..=64` ASCII `[a-z0-9_.-]`).
pub const MAX_POLICY_LAYER_NAME_LEN: usize = 64;

/// Maximum number of named capability filter layers permitted on a single [`crate::store::BotPolicy`].
pub const MAX_POLICY_LAYERS: usize = 32;

/// Canonical policy layer key managed by Foreground `spawn(groups)` and `patch_bot(groups)` sugar.
pub const MOUNT_POLICY_LAYER: &str = "mount";

/// Stage-1 kernel exposure gate declaring which agent tier may mount a [`CapabilityGroup`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityExposure {
    /// Mounted exclusively on the singleton Foreground mind.
    Foreground,
    /// Mounted exclusively on specialist Bots (default for external MCP servers, plugins, and nodes).
    #[default]
    Bot,
    /// Mounted on both Foreground and Bots.
    Both,
}

impl CapabilityExposure {
    /// Returns `true` when this exposure permits mounting on Foreground.
    #[inline]
    pub const fn allows_foreground(self) -> bool {
        matches!(self, Self::Foreground | Self::Both)
    }

    /// Returns `true` when this exposure permits mounting on a `Bot`.
    #[inline]
    pub const fn allows_bot(self) -> bool {
        matches!(self, Self::Bot | Self::Both)
    }
}

/// Disposition policy when an in-flight capability execution is interrupted or cancelled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptPolicy {
    /// Propagate cancellation immediately and abort execution.
    #[default]
    Cancel,
    /// Detach long-running external execution without aborting the remote process.
    Detach,
    /// Run critical execution to completion before honoring non-fatal cancellation.
    Atomic,
}

/// Declarative specification of a single callable tool inside a [`CapabilityGroup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySpec {
    /// Raw capability name within its group (`^[a-zA-Z0-9_-]{1,32}$`).
    pub name: String,
    /// Operational usage manual exposed to the model mounting this capability.
    pub description: String,
    /// JSON Schema describing expected `args`.
    pub params_schema: Value,
    /// Local mutual-exclusion lock keys or `{field}` argument templates (`empty` means lock-free).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<String>,
    /// Cancellation handling policy during active execution.
    #[serde(default)]
    pub interrupt_policy: InterruptPolicy,
}

/// Cohesive bundle of capabilities registered by an MCP server, plugin, or remote node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGroup {
    /// Group identifier (`^[a-zA-Z0-9_-]{1,30}$`, without consecutive `"__"`).
    pub name: String,
    /// Stage-1 mounting domain (`Foreground`, `Bot`, or `Both`).
    #[serde(default)]
    pub exposure: CapabilityExposure,
    /// Concise high-level capability declaration exposed to Foreground's `Zone 0B` (maps to MCP `serverInfo.description`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// Optional operational instructions injected into a Bot's `Zone B0C` (maps to MCP `InitializeResult.instructions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Individual callable tools belonging to this group.
    pub entries: Vec<CapabilitySpec>,
}

/// Sorted `(group, claim)` pair rendered into Foreground's `Zone 0B` system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupClaim {
    /// Registered group name.
    pub group: String,
    /// One-sentence capability summary.
    pub claim: String,
}

/// Structured capability invocation emitted by a model turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityCall {
    /// Correlation identifier pairing this call with its `CapabilityResult`.
    pub call_id: String,
    /// Encoded capability name (`<tool>` for `"kernel"`, `<group>__<tool>` for external groups).
    pub name: String,
    /// Structured JSON arguments validated against `CapabilitySpec::params_schema`.
    pub args: Value,
}

/// Pure, semantic-free coordinate matching a registered capability by exact tool name,
/// capability group name, or owning extension/node [`SourceId`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CapabilitySelector {
    /// Matches one exact encoded capability name (e.g. `"talk"`, `"node_cloud_ws__exec"`).
    Tool(String),
    /// Matches every capability inside one registered group (e.g. `"kernel"`, `"node_cloud_repo_a"`).
    Group(String),
    /// Matches every capability group owned by one extension/node [`SourceId`] (e.g. `"node:cloud"`).
    Source(SourceId),
}

impl CapabilitySelector {
    /// Returns `true` when this selector matches the capability identified by
    /// `(encoded_name, group_name, source_id)`.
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

/// Declarative per-layer capability filter rule evaluated inside [`crate::store::BotPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CapabilityRule {
    /// Permit every `CapabilityExposure::allows_bot()` capability except those matching `deny`.
    All {
        /// Selectors explicitly excluded by this layer.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deny: Vec<CapabilitySelector>,
    },
    /// Least-privilege allowlist: permit ONLY capabilities matching `allow` and NOT matching `deny`.
    /// An empty `allow` list permits zero capabilities (pure zero-tool sandbox).
    AllowOnly {
        /// Selectors explicitly permitted by this layer.
        #[serde(default)]
        allow: Vec<CapabilitySelector>,
        /// Selectors explicitly excluded even if matched by `allow`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deny: Vec<CapabilitySelector>,
    },
}

impl CapabilityRule {
    /// Builds an [`CapabilityRule::AllowOnly`] mounting `"kernel"` built-ins plus the given group
    /// names (deduplicated in insertion order), used by Foreground `spawn(groups)` / `patch_bot(groups)`.
    #[must_use]
    pub fn allow_groups_with_kernel<I, S>(groups: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut allow = vec![CapabilitySelector::Group(KERNEL_GROUP_NAME.to_owned())];
        for raw in groups {
            let group = raw.into();
            let sel = CapabilitySelector::Group(group);
            if !allow.contains(&sel) {
                allow.push(sel);
            }
        }
        Self::AllowOnly {
            allow,
            deny: Vec::new(),
        }
    }

    /// Returns `true` when this rule permits the capability `(encoded_name, group_name, source_id)`.
    #[must_use]
    pub fn allows(
        &self,
        encoded_name: &str,
        group_name: &str,
        source_id: Option<&SourceId>,
    ) -> bool {
        match self {
            Self::All { deny } => !deny
                .iter()
                .any(|sel| sel.matches(encoded_name, group_name, source_id)),
            Self::AllowOnly { allow, deny } => {
                allow
                    .iter()
                    .any(|sel| sel.matches(encoded_name, group_name, source_id))
                    && !deny
                        .iter()
                        .any(|sel| sel.matches(encoded_name, group_name, source_id))
            }
        }
    }

    /// Validates and normalizes every selector inside this rule.
    pub fn normalize(&self) -> Result<Self, String> {
        match self {
            Self::All { deny } => Ok(Self::All {
                deny: normalize_selectors(deny)?,
            }),
            Self::AllowOnly { allow, deny } => Ok(Self::AllowOnly {
                allow: normalize_selectors(allow)?,
                deny: normalize_selectors(deny)?,
            }),
        }
    }
}

fn normalize_selectors(raw: &[CapabilitySelector]) -> Result<Vec<CapabilitySelector>, String> {
    let mut out = Vec::with_capacity(raw.len());
    for sel in raw {
        let normalized = sel.normalize()?;
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

/// Validates a [`crate::store::BotPolicy`] layer key (`1..=64` ASCII `[a-z0-9_.-]`).
#[inline]
#[must_use]
pub fn is_valid_policy_layer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_POLICY_LAYER_NAME_LEN
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Validates an encoded capability name (`<name>` for `"kernel"`, or `<group>__<name>`).
#[inline]
#[must_use]
pub fn is_valid_encoded_capability_name(encoded: &str) -> bool {
    if let Some((group, name)) = encoded.split_once("__") {
        group != KERNEL_GROUP_NAME && is_valid_group_name(group) && is_valid_capability_name(name)
    } else {
        is_valid_capability_name(encoded)
    }
}

/// Validates that `name` is `1..=MAX_GROUP_NAME_LEN` ASCII `[a-zA-Z0-9_-]` characters and contains no `"__"`.
#[inline]
pub fn is_valid_group_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_GROUP_NAME_LEN
        && !name.contains("__")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Validates that `name` is `1..=MAX_CAPABILITY_NAME_LEN` ASCII `[a-zA-Z0-9_-]` characters.
#[inline]
pub fn is_valid_capability_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CAPABILITY_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Encodes `(group, name)` into the provider-safe callable capability name (`<= 64` chars).
#[inline]
pub fn encode_capability_name(group: &str, name: &str) -> String {
    if group == KERNEL_GROUP_NAME {
        name.to_owned()
    } else {
        format!("{group}__{name}")
    }
}

/// Decodes an encoded callable capability name back into `(group, raw_capability_name)`.
#[inline]
pub fn decode_capability_name(encoded: &str) -> (&str, &str) {
    encoded
        .split_once("__")
        .unwrap_or((KERNEL_GROUP_NAME, encoded))
}

/// Sanitizes an arbitrary identifier (such as `SourceId("node:macbook")`) into a valid group-name segment
/// without consecutive underscores.
pub fn sanitize_group_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            last_underscore = false;
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "remote".to_owned()
    } else {
        out
    }
}

/// Returns `true` when `source_id` has exact canonical `<kind>:<slug>` form where `<kind>` is
/// lowercase ASCII alphanumeric (`[a-z0-9]+`) and `<slug>` is lowercase ASCII kebab-case
/// (`[a-z0-9-]+`, zero `_`, zero `:`). For such canonical sources (`ext:<id>`, `node:<host>`),
/// `<kind>_<slug>_<group>` is mathematically injective without needing a hash suffix.
fn is_canonical_colon_source(raw: &str) -> bool {
    let Some((kind, slug)) = raw.split_once(':') else {
        return false;
    };
    !kind.is_empty()
        && !slug.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Computes the deterministic, collision-free capability group name (`<= MAX_GROUP_NAME_LEN`)
/// for an out-of-process extension or remote node identified by `source_id`.
///
/// Canonical `<kind>:<kebab-slug>` sources (including all [`crate::ExtensionId`]-derived `ext:<id>`
/// sources, which forbid `_`) encode cleanly as `<kind>_<slug>_<group>` whenever `<= 30` chars.
/// Non-canonical sources (containing `_` or lacking `:`) and names exceeding `30` chars always
/// include a deterministic 4-hex FNV-1a disambiguator tag over `(source_id, group_name)`.
#[must_use]
pub fn namespace_remote_group(source_id: &SourceId, group_name: &str) -> String {
    let prefix = sanitize_group_segment(source_id.as_str());
    let suffix = sanitize_group_segment(group_name);
    let combined = format!("{prefix}_{suffix}");
    if is_canonical_colon_source(source_id.as_str()) && combined.len() <= MAX_GROUP_NAME_LEN {
        return combined;
    }

    // Fold 32-bit FNV-1a into a deterministic 4-hex-char tag so ambiguous/long providers never collide.
    let hash = fnv1a_32(&[source_id.as_str(), group_name]);
    let tag = format!("{:04x}", (hash >> 16) ^ (hash & 0xffff));

    if suffix.len().saturating_add(6) <= MAX_GROUP_NAME_LEN {
        let max_prefix = MAX_GROUP_NAME_LEN - suffix.len() - 6;
        let trimmed = prefix[..max_prefix.min(prefix.len())].trim_end_matches('_');
        if trimmed.is_empty() {
            format!("{tag}_{suffix}")
        } else {
            format!("{trimmed}_{tag}_{suffix}")
        }
    } else {
        let max_suffix = MAX_GROUP_NAME_LEN - 5;
        let trimmed = suffix[..max_suffix.min(suffix.len())]
            .trim_start_matches('_')
            .trim_end_matches('_');
        if trimmed.is_empty() {
            tag
        } else {
            format!("{tag}_{trimmed}")
        }
    }
}

/// Computes the exact callable capability name exposed by the kernel for a remote extension's
/// `(source_id, raw_group, raw_capability_name)` tuple.
#[must_use]
pub fn encode_remote_capability_name(
    source_id: &SourceId,
    group_name: &str,
    capability_name: &str,
) -> String {
    let namespaced = namespace_remote_group(source_id, group_name);
    encode_capability_name(&namespaced, capability_name)
}

fn fnv1a_32(parts: &[&str]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}
