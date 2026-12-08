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

/// Stage-1 kernel exposure gate declaring which agent tier may mount a [`CapabilityGroup`]
/// or [`crate::runtime::StaticSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentExposure {
    /// Mounted exclusively on the singleton Foreground mind.
    Foreground,
    /// Mounted exclusively on specialist Bots.
    Bot,
    /// Mounted on both Foreground and Bots.
    Both,
}

impl AgentExposure {
    /// Serde default helper returning [`AgentExposure::Bot`] (default for external [`CapabilityGroup`]s).
    #[inline]
    #[must_use]
    pub const fn bot() -> Self {
        Self::Bot
    }

    /// Serde default helper returning [`AgentExposure::Both`] (default for [`crate::runtime::StaticSlot`]s).
    #[inline]
    #[must_use]
    pub const fn both() -> Self {
        Self::Both
    }

    /// Stable lowercase label matching serde wire representation.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Bot => "bot",
            Self::Both => "both",
        }
    }

    /// Returns `true` when this exposure permits mounting on Foreground.
    #[inline]
    #[must_use]
    pub const fn allows_foreground(self) -> bool {
        matches!(self, Self::Foreground | Self::Both)
    }

    /// Returns `true` when this exposure permits mounting on a `Bot`.
    #[inline]
    #[must_use]
    pub const fn allows_bot(self) -> bool {
        matches!(self, Self::Bot | Self::Both)
    }
}

impl std::fmt::Display for AgentExposure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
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
    /// Stage-1 mounting domain (`Foreground`, `Bot`, or `Both`; defaults to `Bot`).
    #[serde(default = "AgentExposure::bot")]
    pub exposure: AgentExposure,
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

/// Structured summary of an online [`CapabilityGroup`] exposed by Control Plane `"capability.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGroupSummary {
    /// Namespaced group identifier (e.g. `"kernel"`, `"ext_mcp_github"`, `"node_mac_work"`).
    pub name: String,
    /// Owning remote extension or node [`SourceId`] (`None` for kernel built-ins and host-local groups).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SourceId>,
    /// Stage-1 mounting domain (`Foreground`, `Bot`, or `Both`).
    pub exposure: AgentExposure,
    /// Optional concise capability claim shown in Foreground's `Zone 0B`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// Optional operational instructions shown in Bot's `Zone B0C`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Callable capabilities belonging to this group (with encoded wire names).
    pub entries: Vec<CapabilitySpec>,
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
    /// Non-empty syntax diagnostic when the provider emitted malformed or non-object JSON
    /// tool arguments (`args` remains an empty JSON object for wire-safe history replay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_parse_error: Option<String>,
}

impl CapabilityCall {
    /// Constructs a [`CapabilityCall`] with valid parsed JSON `args` and no parse error.
    #[inline]
    #[must_use]
    pub fn new(call_id: impl Into<String>, name: impl Into<String>, args: Value) -> Self {
        Self {
            call_id: call_id.into(),
            name: name.into(),
            args,
            args_parse_error: None,
        }
    }
}

/// Formats a canonical single-line/multi-line semantic capability error `[<code>] <message>`
/// shared across `kernel` and `sdk`.
///
/// Strips redundant leading `"<code_words>: "` prefixes (for example `"invalid argument: "`
/// paired with `"invalid_argument"`) so model-facing errors never stutter.
#[must_use]
pub fn format_capability_error(code: &str, message: &str) -> String {
    let clean_code = code.trim();
    let effective_code = if clean_code.is_empty() {
        "capability_error"
    } else {
        clean_code
    };
    let trimmed_msg = message.trim();
    if trimmed_msg.is_empty() {
        return format!("[{effective_code}]");
    }

    let tag = format!("[{effective_code}]");
    if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed_msg, &tag)
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return trimmed_msg.to_owned();
    }

    let clean_msg = strip_redundant_error_prefix(effective_code, trimmed_msg);
    if clean_msg.is_empty() {
        tag
    } else {
        format!("{tag} {clean_msg}")
    }
}

fn strip_redundant_error_prefix<'a>(code: &str, message: &'a str) -> &'a str {
    let spaced = code.replace('_', " ");
    let candidates = [
        format!("{code}:"),
        format!("{spaced}:"),
        format!("conflict ({code}):"),
    ];
    for prefix in &candidates {
        if let Some(rest) = strip_ascii_prefix_ignore_case(message, prefix) {
            return rest.trim_start();
        }
    }
    message
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &input[prefix.len()..])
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
