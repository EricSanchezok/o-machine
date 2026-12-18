// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability group declarations (`CapabilityGroup`), exposure gates, collision-free `<group>__<tool>`
//! encoding, and structured `CapabilityCall` contracts aligned 1:1 with MCP `2025-11-25`.

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::id::SourceId;

/// Reserved group name for kernel built-in capabilities (`spawn`, `patch_bot`, `stop`, `close`,
/// `send`, `talk`, `query_bots`, `read_blob`, `read_skill`).
pub const KERNEL_GROUP_NAME: &str = "kernel";

/// Built-in Foreground capability spawning a persistent specialist `Bot`.
pub const KERNEL_CAPABILITY_SPAWN: &str = "spawn";
/// Built-in Foreground capability updating an existing `Bot`'s metadata or mount policy.
pub const KERNEL_CAPABILITY_PATCH_BOT: &str = "patch_bot";
/// Built-in Foreground capability interrupting a running `Bot`.
pub const KERNEL_CAPABILITY_STOP: &str = "stop";
/// Built-in Foreground capability retiring and archiving a `Bot`.
pub const KERNEL_CAPABILITY_CLOSE: &str = "close";
/// Built-in Foreground capability delivering an outbound message to an external human channel.
pub const KERNEL_CAPABILITY_SEND: &str = "send";
/// Built-in shared capability delivering an asynchronous message between Foreground and `Bot`s.
pub const KERNEL_CAPABILITY_TALK: &str = "talk";
/// Built-in shared capability querying persistent `Bot`s beyond the live roster.
pub const KERNEL_CAPABILITY_QUERY_BOTS: &str = "query_bots";
/// Built-in shared capability reading UTF-8 slices or reloading media assets from `BlobStore`.
pub const KERNEL_CAPABILITY_READ_BLOB: &str = "read_blob";
/// Built-in `Bot`-exclusive capability reading files from mounted cloud/remote `Skill`s.
pub const KERNEL_CAPABILITY_READ_SKILL: &str = "read_skill";

/// Exhaustive list of all kernel built-in capability names in the reserved `"kernel"` group.
pub const KERNEL_BUILTIN_CAPABILITIES: &[&str] = &[
    KERNEL_CAPABILITY_SPAWN,
    KERNEL_CAPABILITY_PATCH_BOT,
    KERNEL_CAPABILITY_STOP,
    KERNEL_CAPABILITY_CLOSE,
    KERNEL_CAPABILITY_SEND,
    KERNEL_CAPABILITY_TALK,
    KERNEL_CAPABILITY_QUERY_BOTS,
    KERNEL_CAPABILITY_READ_BLOB,
    KERNEL_CAPABILITY_READ_SKILL,
];

/// Maximum length of a `CapabilityGroup::name` (`<= 30` so `<group>__<tool>` never exceeds `64` chars).
pub const MAX_GROUP_NAME_LEN: usize = 30;

/// Maximum length of a `CapabilitySpec::name` (`<= 32` so `<group>__<name>` never exceeds `64` chars).
pub const MAX_CAPABILITY_NAME_LEN: usize = 32;

/// Maximum UTF-8 byte length of a single declared resource pattern in [`CapabilityEffect`] or `locks`.
pub const MAX_RESOURCE_PATTERN_LEN: usize = 128;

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

    /// Intersects two Stage-1 exposure gates, returning `None` when they are disjoint
    /// (for example `Foreground` vs `Bot`).
    #[inline]
    #[must_use]
    pub const fn intersect(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Both, narrowed) | (narrowed, Self::Both) => Some(narrowed),
            (Self::Foreground, Self::Foreground) => Some(Self::Foreground),
            (Self::Bot, Self::Bot) => Some(Self::Bot),
            (Self::Foreground, Self::Bot) | (Self::Bot, Self::Foreground) => None,
        }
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
    /// Cooperatively hand off long-running work to background on `Priority::High` or
    /// `Priority::Urgent` inbox arrivals (`ctx.detach` / `CapabilityDetach`), returning the
    /// capability's normal handle payload while hard turn abort (`turn_abort` / budget expiry)
    /// still cancels execution via `ctx.cancel`.
    Detach,
    /// Run critical execution to completion before honoring non-fatal cancellation.
    Atomic,
}

/// Declarative side-effect scheduling class and resource read/write patterns of a [`CapabilitySpec`].
///
/// Uses a single tagged enum with `deny_unknown_fields` so illegal combinations (such as a
/// `ReadOnly` capability declaring write resources) are unrepresentable at compile time and
/// rejected fail-closed during deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CapabilityEffect {
    /// Pure read: safe to execute directly during speculative trajectory steps.
    ReadOnly {
        /// Resource patterns read by this capability (e.g. `"bot:*"`, `"memory:{scope}"`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
    },
    /// Deferrable side effect: buffered in private `B_u` during speculative steps and released
    /// atomically/idempotently on commit or Early Semantic Barrier flush.
    Deferrable {
        /// Resource patterns read by this capability.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
        /// Resource patterns written or externally affected by this capability.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        writes: Vec<String>,
    },
    /// Immediate / irreversible side effect (fail-closed default): triggers an Early Semantic
    /// Barrier acquiring the exclusive serialization lease before execution.
    Immediate {
        /// Resource patterns read by this capability.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
        /// Resource patterns written or externally affected by this capability.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        writes: Vec<String>,
    },
}

impl Default for CapabilityEffect {
    #[inline]
    fn default() -> Self {
        Self::Immediate {
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }
}

impl CapabilityEffect {
    /// Constructs a [`CapabilityEffect::ReadOnly`] declaration with read resource patterns.
    #[inline]
    #[must_use]
    pub fn read_only(reads: Vec<String>) -> Self {
        Self::ReadOnly { reads }
    }

    /// Constructs a [`CapabilityEffect::Deferrable`] declaration with read and write resource patterns.
    #[inline]
    #[must_use]
    pub fn deferrable(reads: Vec<String>, writes: Vec<String>) -> Self {
        Self::Deferrable { reads, writes }
    }

    /// Constructs a [`CapabilityEffect::Immediate`] declaration with read and write resource patterns.
    #[inline]
    #[must_use]
    pub fn immediate(reads: Vec<String>, writes: Vec<String>) -> Self {
        Self::Immediate { reads, writes }
    }

    /// Returns `true` when this value equals the fail-closed default (`Immediate` with empty sets).
    #[inline]
    #[must_use]
    pub fn is_default(&self) -> bool {
        matches!(self, Self::Immediate { reads, writes } if reads.is_empty() && writes.is_empty())
    }

    /// Returns `true` when this capability is declared [`CapabilityEffect::ReadOnly`].
    #[inline]
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly { .. })
    }

    /// Returns `true` when this capability is declared [`CapabilityEffect::Deferrable`].
    #[inline]
    #[must_use]
    pub const fn is_deferrable(&self) -> bool {
        matches!(self, Self::Deferrable { .. })
    }

    /// Returns `true` when this capability is declared [`CapabilityEffect::Immediate`].
    #[inline]
    #[must_use]
    pub const fn is_immediate(&self) -> bool {
        matches!(self, Self::Immediate { .. })
    }

    /// Borrows the declared read resource patterns.
    #[inline]
    #[must_use]
    pub fn reads(&self) -> &[String] {
        match self {
            Self::ReadOnly { reads }
            | Self::Deferrable { reads, .. }
            | Self::Immediate { reads, .. } => reads,
        }
    }

    /// Borrows the declared write resource patterns (always empty for [`CapabilityEffect::ReadOnly`]).
    #[inline]
    #[must_use]
    pub fn writes(&self) -> &[String] {
        match self {
            Self::ReadOnly { .. } => &[],
            Self::Deferrable { writes, .. } | Self::Immediate { writes, .. } => writes,
        }
    }

    /// Returns the canonical `snake_case` wire/UI label (`"read_only"`, `"deferrable"`, or `"immediate"`).
    #[inline]
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::ReadOnly { .. } => "read_only",
            Self::Deferrable { .. } => "deferrable",
            Self::Immediate { .. } => "immediate",
        }
    }

    /// Validates every declared `reads` and `writes` resource pattern via
    /// [`is_valid_resource_pattern`].
    ///
    /// # Errors
    ///
    /// Returns `Err((field, invalid_pattern))` naming the first invalid pattern in `"reads"` or
    /// `"writes"`.
    pub fn validate_patterns(&self) -> std::result::Result<(), (&'static str, &str)> {
        for (field, patterns) in [("reads", self.reads()), ("writes", self.writes())] {
            for pattern in patterns {
                if !is_valid_resource_pattern(pattern) {
                    return Err((field, pattern));
                }
            }
        }
        Ok(())
    }
}

/// Canonical portable interface family name for workspace shell providers (`workspace@1.0`).
pub const WORKSPACE_INTERFACE_NAME: &str = "workspace";

/// Canonical operation name required on `workspace@1.0` to guarantee `om-call` CLI availability.
pub const WORKSPACE_EXEC_OPERATION: &str = "exec";

/// Canonical background process management operation on `workspace@1.0`.
pub const WORKSPACE_PROC_OPERATION: &str = "proc";

/// Returns `true` when `(interface, raw_capability_name)` refers to a `workspace@1.x` shell
/// execution or process-management primitive (`exec` / `proc`) that must not be invoked
/// recursively via `om-call`.
#[must_use]
pub fn is_workspace_shell_capability(
    interface: Option<&crate::InterfaceContract>,
    raw_capability_name: &str,
) -> bool {
    interface
        .is_some_and(|iface| iface.name() == WORKSPACE_INTERFACE_NAME && iface.version().major == 1)
        && matches!(
            raw_capability_name,
            WORKSPACE_EXEC_OPERATION | WORKSPACE_PROC_OPERATION
        )
}

/// Declares how a mounted capability is exposed to an LLM actor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationSurface {
    /// Mounted directly in the LLM JSON tool schema list and callable via workspace `om-call`.
    #[default]
    Direct,
    /// Omitted from LLM JSON tool schemas and invoked via workspace `om-call` CLI.
    /// Valid only inside `Bot`-exposed groups requiring `workspace@1.0` (`exec`).
    CliOnly,
}

impl InvocationSurface {
    /// Returns `true` when this surface is [`InvocationSurface::Direct`].
    #[inline]
    #[must_use]
    pub const fn is_direct(self) -> bool {
        matches!(self, Self::Direct)
    }

    /// Returns `true` when this surface is [`InvocationSurface::CliOnly`].
    #[inline]
    #[must_use]
    pub const fn is_cli_only(self) -> bool {
        matches!(self, Self::CliOnly)
    }

    /// Stable lowercase wire label (`"direct"` or `"cli_only"`).
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::CliOnly => "cli_only",
        }
    }
}

impl std::fmt::Display for InvocationSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Execution channel through which a capability invocation arrives at the kernel and extensions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationChannel {
    /// Direct LLM JSON tool call inside a Foreground or Bot turn.
    #[default]
    DirectTool,
    /// Out-of-turn or scripted Bot capability invocation via the workspace `om-call` CLI bridge.
    CliBridge,
}

impl InvocationChannel {
    /// Returns `true` when this invocation arrived via [`InvocationChannel::DirectTool`].
    #[inline]
    #[must_use]
    pub const fn is_direct_tool(self) -> bool {
        matches!(self, Self::DirectTool)
    }

    /// Returns `true` when this invocation arrived via [`InvocationChannel::CliBridge`].
    #[inline]
    #[must_use]
    pub const fn is_cli_bridge(self) -> bool {
        matches!(self, Self::CliBridge)
    }

    /// Stable lowercase wire label (`"direct_tool"` or `"cli_bridge"`).
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectTool => "direct_tool",
            Self::CliBridge => "cli_bridge",
        }
    }
}

impl std::fmt::Display for InvocationChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_direct_surface(surface: &InvocationSurface) -> bool {
    surface.is_direct()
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
    /// Optional per-entry Stage-1 exposure narrowing within the enclosing [`CapabilityGroup`].
    ///
    /// When `None`, the entry inherits [`CapabilityGroup::exposure`]. When `Some`, the kernel
    /// intersects it with the group exposure and rejects disjoint combinations at registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<AgentExposure>,
    /// Local mutual-exclusion lock keys or `{field}` argument templates (`empty` means lock-free).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<String>,
    /// Cancellation handling policy during active execution.
    #[serde(default)]
    pub interrupt_policy: InterruptPolicy,
    /// Declarative side-effect scheduling class and resource read/write patterns.
    /// Defaults to fail-closed [`CapabilityEffect::Immediate`] with empty resource sets.
    #[serde(default, skip_serializing_if = "CapabilityEffect::is_default")]
    pub effect: CapabilityEffect,
    /// Exposure surface (`Direct` in LLM JSON tool schemas or `CliOnly` via workspace `om-call`).
    #[serde(default, skip_serializing_if = "is_direct_surface")]
    pub surface: InvocationSurface,
}

impl CapabilitySpec {
    /// Constructs a lock-free, group-inheriting [`CapabilitySpec`] with default cancel policy,
    /// fail-closed [`CapabilityEffect::Immediate`], and [`InvocationSurface::Direct`].
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        params_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            params_schema,
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: CapabilityEffect::default(),
            surface: InvocationSurface::Direct,
        }
    }

    /// Narrows Stage-1 exposure for this individual entry within its enclosing [`CapabilityGroup`].
    #[must_use]
    pub const fn with_exposure(mut self, exposure: AgentExposure) -> Self {
        self.exposure = Some(exposure);
        self
    }

    /// Attaches local mutual-exclusion lock key templates.
    #[must_use]
    pub fn with_locks(mut self, locks: Vec<String>) -> Self {
        self.locks = locks;
        self
    }

    /// Sets the cancellation handling policy for in-flight invocations.
    #[must_use]
    pub const fn with_interrupt_policy(mut self, policy: InterruptPolicy) -> Self {
        self.interrupt_policy = policy;
        self
    }

    /// Sets the declarative side-effect scheduling class and resource patterns.
    #[must_use]
    pub fn with_effect(mut self, effect: CapabilityEffect) -> Self {
        self.effect = effect;
        self
    }

    /// Sets the invocation surface (`Direct` vs `CliOnly`).
    #[must_use]
    pub const fn with_surface(mut self, surface: InvocationSurface) -> Self {
        self.surface = surface;
        self
    }
}

/// Cohesive bundle of capabilities registered by an MCP server, plugin, or remote node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityGroup {
    /// Group identifier (`^[a-zA-Z0-9_-]{1,30}$`, without consecutive `"__"`).
    pub name: String,
    /// Stage-1 mounting domain (`Foreground`, `Bot`, or `Both`; defaults to `Bot`).
    #[serde(default = "AgentExposure::bot")]
    pub exposure: AgentExposure,
    /// Optional portable [`crate::InterfaceContract`] provided by this group, independent of its routing name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<crate::InterfaceContract>,
    /// Optional portable interface prerequisites required on the same actor for this group to be active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<crate::InterfaceRequirement>,
    /// Concise high-level capability declaration exposed to Foreground's `Zone 0B` (maps to MCP `serverInfo.description`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// Optional operational instructions injected into the mounting actor's static system zone
    /// (maps to MCP `InitializeResult.instructions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Individual callable tools belonging to this group.
    pub entries: Vec<CapabilitySpec>,
}

/// Sorted `(group, claim)` pair rendered into Foreground's static delegatable-groups section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupClaim {
    /// Registered group name.
    pub group: String,
    /// One-sentence capability summary.
    pub claim: String,
}

/// Sorted `(group, capabilities, cli_capabilities, instructions)` manual rendered into an actor's static system zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupInstructions {
    /// Registered namespaced group name (e.g. `"ext_workspace_ws"`, `"ext_scheduler_jobs"`).
    pub group: String,
    /// Exact encoded wire capability names from this group mounted directly as LLM JSON tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Short CLI command aliases (e.g. `"minecraft design_blueprint"`) for `CliOnly` entries in this group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli_capabilities: Vec<String>,
    /// Link-resolved group-level operational instructions.
    pub instructions: String,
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
    /// Optional portable [`crate::InterfaceContract`] advertised by this group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<crate::InterfaceContract>,
    /// Optional portable interface prerequisites required on the same actor for this group to be active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<crate::InterfaceRequirement>,
    /// Optional concise capability claim surfaced for Bot-delegatable groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// Optional operational instructions surfaced to actors mounting this group.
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

/// Result of expanding link-time capability prompt symbols (`{{group}}`, `{{tool:<raw>}}`,
/// `{{builtin:<name>}}`) for one [`CapabilityGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityTemplateLink {
    /// Expanded text with recognized tokens replaced by their exact wire names.
    pub text: String,
    /// Recognized `{{tool:...}}` or `{{builtin:...}}` tokens whose target was not in scope.
    pub unresolved: Vec<String>,
}

/// Expands link-time capability prompt symbols for one [`CapabilityGroup`].
///
/// Supported tokens:
/// - `{{group}}` -> `namespaced_group`
/// - `{{tool:<raw>}}` -> `encode_capability_name(namespaced_group, raw)` when `raw` is in `raw_capability_names`
/// - `{{builtin:<name>}}` -> `<name>` when `<name>` is in [`KERNEL_BUILTIN_CAPABILITIES`]
///
/// Any unrecognized `{{...}}` expression (such as Jinja/Mustache/GitHub Actions syntax inside
/// third-party MCP descriptions) is preserved verbatim without adding an unresolved diagnostic.
#[must_use]
pub fn link_capability_template(
    input: &str,
    namespaced_group: &str,
    raw_capability_names: &[&str],
) -> CapabilityTemplateLink {
    if !input.contains("{{") {
        return CapabilityTemplateLink {
            text: input.to_owned(),
            unresolved: Vec::new(),
        };
    }

    let mut out = String::with_capacity(input.len() + 32);
    let mut unresolved = Vec::new();
    let mut cursor = 0_usize;

    while let Some(rel_open) = input[cursor..].find("{{") {
        let open = cursor + rel_open;
        out.push_str(&input[cursor..open]);

        let after_open = open + 2;
        let Some(rel_close) = input[after_open..].find("}}") else {
            out.push_str(&input[open..]);
            return CapabilityTemplateLink {
                text: out,
                unresolved,
            };
        };
        let close = after_open + rel_close;
        let inner = &input[after_open..close];

        if let Some(nested_open) = inner.find("{{") {
            let advance = after_open + nested_open;
            out.push_str(&input[open..advance]);
            cursor = advance;
            continue;
        }

        let raw_token = &input[open..close + 2];
        if inner == "group" {
            out.push_str(namespaced_group);
        } else if let Some(raw_cap) = inner.strip_prefix("tool:") {
            if !raw_cap.is_empty() && raw_capability_names.contains(&raw_cap) {
                out.push_str(&encode_capability_name(namespaced_group, raw_cap));
            } else {
                unresolved.push(raw_token.to_owned());
                out.push_str(raw_token);
            }
        } else if let Some(builtin_name) = inner.strip_prefix("builtin:") {
            if !builtin_name.is_empty() && KERNEL_BUILTIN_CAPABILITIES.contains(&builtin_name) {
                out.push_str(builtin_name);
            } else {
                unresolved.push(raw_token.to_owned());
                out.push_str(raw_token);
            }
        } else {
            out.push_str(raw_token);
        }

        cursor = close + 2;
    }

    out.push_str(&input[cursor..]);
    CapabilityTemplateLink {
        text: out,
        unresolved,
    }
}

/// Recursively links capability prompt symbols inside JSON Schema `"description"` string values
/// without altering `enum`, `const`, `pattern`, `default`, `examples`, property names, or schema
/// structure. Returns any unresolved `{{tool:...}}` / `{{builtin:...}}` tokens encountered.
pub fn link_schema_descriptions(
    schema: &mut Value,
    namespaced_group: &str,
    raw_capability_names: &[&str],
) -> Vec<String> {
    let mut unresolved = Vec::new();
    link_schema_node(
        schema,
        namespaced_group,
        raw_capability_names,
        false,
        &mut unresolved,
    );
    unresolved
}

fn link_schema_node(
    node: &mut Value,
    namespaced_group: &str,
    raw_capability_names: &[&str],
    in_properties_map: bool,
    unresolved: &mut Vec<String>,
) {
    match node {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if !in_properties_map
                    && matches!(key.as_str(), "default" | "examples" | "const" | "enum")
                {
                    continue;
                }
                if !in_properties_map
                    && key == "description"
                    && let Value::String(text) = value
                {
                    let linked =
                        link_capability_template(text, namespaced_group, raw_capability_names);
                    *text = linked.text;
                    unresolved.extend(linked.unresolved);
                } else {
                    let child_is_properties = !in_properties_map && key == "properties";
                    link_schema_node(
                        value,
                        namespaced_group,
                        raw_capability_names,
                        child_is_properties,
                        unresolved,
                    );
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                link_schema_node(
                    item,
                    namespaced_group,
                    raw_capability_names,
                    false,
                    unresolved,
                );
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Validates a declared resource pattern used in [`CapabilityEffect`] (`reads` / `writes`).
///
/// Rules:
/// - `1..=MAX_RESOURCE_PATTERN_LEN` UTF-8 bytes with no whitespace or control characters.
/// - Optional prefix wildcard `*` is permitted only as the final character.
/// - `{field}` placeholders must be balanced, non-empty, and contain no nested `{`, `}`, or `*`.
#[must_use]
pub fn is_valid_resource_pattern(pattern: &str) -> bool {
    if pattern.is_empty()
        || pattern.len() > MAX_RESOURCE_PATTERN_LEN
        || pattern
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    if let Some(star_idx) = pattern.find('*')
        && star_idx != pattern.len() - 1
    {
        return false;
    }

    let mut in_brace = false;
    let mut field_len = 0_usize;
    for ch in pattern.chars() {
        match ch {
            '{' => {
                if in_brace {
                    return false;
                }
                in_brace = true;
                field_len = 0;
            }
            '}' => {
                if !in_brace || field_len == 0 {
                    return false;
                }
                in_brace = false;
            }
            '*' if in_brace => return false,
            _ if in_brace => field_len += 1,
            _ => {}
        }
    }
    !in_brace
}

/// Interpolates `{field}` placeholders in `CapabilitySpec::locks` patterns using top-level
/// scalar JSON fields in `args`. Missing or non-scalar fields remain literal `{field}`.
#[must_use]
pub fn resolve_lock_keys(patterns: &[String], args: &Value) -> Vec<String> {
    let obj = args.as_object();
    patterns
        .iter()
        .map(|pattern| {
            let Some(map) = obj else {
                return pattern.clone();
            };
            let mut resolved = String::with_capacity(pattern.len());
            let mut rest = pattern.as_str();
            while let Some(open) = rest.find('{') {
                resolved.push_str(&rest[..open]);
                let after_open = &rest[open + 1..];
                if let Some(close) = after_open.find('}') {
                    let key = &after_open[..close];
                    if let Some(scalar) = map.get(key).and_then(format_scalar_arg) {
                        resolved.push_str(&scalar);
                    } else {
                        resolved.push('{');
                        resolved.push_str(key);
                        resolved.push('}');
                    }
                    rest = &after_open[close + 1..];
                } else {
                    resolved.push('{');
                    resolved.push_str(after_open);
                    rest = "";
                }
            }
            resolved.push_str(rest);
            resolved
        })
        .collect()
}

/// Resolves `{field}` placeholders in [`CapabilityEffect`] (`reads` / `writes`) patterns against
/// top-level scalar JSON fields in `args`, deduplicating and sorting deterministically.
///
/// Any missing, empty/whitespace-only, or non-scalar placeholder degrades fail-closed to a
/// trailing prefix wildcard `*` (for example `"memory:{scope}"` without `scope` resolves to
/// `"memory:*"`) so Tier-1 commutativity never silently misses a conflict.
#[must_use]
pub fn resolve_effect_resources(patterns: &[String], args: &Value) -> Vec<String> {
    let obj = args.as_object();
    let mut out = std::collections::BTreeSet::new();
    for pattern in patterns {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut resolved = String::with_capacity(trimmed.len());
        let mut rest = trimmed;
        let mut widened = false;
        while let Some(open) = rest.find('{') {
            resolved.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                widened = true;
                break;
            };
            let key = &after_open[..close];
            let value = obj
                .and_then(|map| map.get(key))
                .and_then(format_non_empty_scalar_arg);
            if let Some(scalar) = value {
                resolved.push_str(&scalar);
                rest = &after_open[close + 1..];
            } else {
                widened = true;
                break;
            }
        }
        if widened {
            if !resolved.ends_with('*') {
                resolved.push('*');
            }
        } else {
            resolved.push_str(rest);
        }
        if !resolved.is_empty() {
            out.insert(resolved);
        }
    }
    out.into_iter().collect()
}

/// Namespaces a resolved resource key by its owning capability scope (`None` -> `"kernel:<key>"`,
/// `Some(source_id)` -> `"<source_id>:<key>"`) so extension wildcards cannot collide across
/// unrelated extensions or kernel built-ins.
#[inline]
#[must_use]
pub fn scope_resource(scope: Option<&SourceId>, resource: &str) -> String {
    let trimmed = resource.trim();
    match scope {
        None => format!("{KERNEL_GROUP_NAME}:{trimmed}"),
        Some(source_id) => format!("{source_id}:{trimmed}"),
    }
}

/// Returns `true` when two resolved resource keys (each either exact or ending with a trailing
/// prefix wildcard `*`) intersect. Symmetric: `resources_overlap(l, r) == resources_overlap(r, l)`.
#[inline]
#[must_use]
pub fn resources_overlap(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    match (left.strip_suffix('*'), right.strip_suffix('*')) {
        (None, None) => left == right,
        (Some(lp), None) => right.starts_with(lp),
        (None, Some(rp)) => left.starts_with(rp),
        (Some(lp), Some(rp)) => lp.starts_with(rp) || rp.starts_with(lp),
    }
}

/// Returns `true` when any resource in `left` overlaps any resource in `right`.
#[inline]
#[must_use]
pub fn resource_sets_overlap(left: &[String], right: &[String]) -> bool {
    left.iter()
        .any(|l| right.iter().any(|r| resources_overlap(l, r)))
}

/// Validates a slice of [`crate::InterfaceRequirement`] entries against cardinality,
/// non-empty operation sets, valid capability names, and duplicate operation constraints.
pub fn validate_interface_requirements(
    requirements: &[crate::InterfaceRequirement],
) -> Result<(), String> {
    if requirements.len() > crate::MAX_INTERFACE_REQUIREMENTS {
        return Err(format!(
            "exceeded maximum of {} interface requirements (got {})",
            crate::MAX_INTERFACE_REQUIREMENTS,
            requirements.len()
        ));
    }
    let mut seen_interfaces = std::collections::BTreeSet::new();
    for req in requirements {
        let iface_key = req.interface.to_string();
        if !seen_interfaces.insert(iface_key.clone()) {
            return Err(format!(
                "duplicate interface requirement '{iface_key}'; combine operations under one entry"
            ));
        }
        if req.operations.is_empty() || req.operations.len() > crate::MAX_REQUIREMENT_OPERATIONS {
            return Err(format!(
                "interface requirement '{}' must list 1..={} operations (got {})",
                req.interface,
                crate::MAX_REQUIREMENT_OPERATIONS,
                req.operations.len()
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for op in &req.operations {
            if !is_valid_capability_name(op) {
                return Err(format!(
                    "interface requirement '{}' contains invalid operation name '{op}'",
                    req.interface
                ));
            }
            if !seen.insert(op.as_str()) {
                return Err(format!(
                    "interface requirement '{}' lists duplicate operation '{op}'",
                    req.interface
                ));
            }
        }
    }
    Ok(())
}

/// Returns `true` when `requirements` explicitly requires a `workspace@1.x` provider exposing `"exec"`.
#[must_use]
pub fn requires_workspace_exec(requirements: &[crate::InterfaceRequirement]) -> bool {
    requirements.iter().any(|req| {
        req.interface.name() == WORKSPACE_INTERFACE_NAME
            && req.interface.version().major == 1
            && req
                .operations
                .iter()
                .any(|op| op == WORKSPACE_EXEC_OPERATION)
    })
}

/// Validates group-level `requires` prerequisites and `CliOnly` entry invariants shared by
/// `kernel::capability::CapabilityRegistry` and out-of-process adapters (such as `extensions/embodied`).
pub fn validate_capability_group_contracts(
    group_name: &str,
    interface: Option<&crate::InterfaceContract>,
    requires: &[crate::InterfaceRequirement],
    entries: &[CapabilitySpec],
    group_exposure: AgentExposure,
) -> Result<(), String> {
    validate_interface_requirements(requires)?;
    if let Some(provided) = interface {
        for req in requires {
            if provided.satisfies(&req.interface) {
                return Err(format!(
                    "capability group '{group_name}' cannot require its own interface '{}'",
                    req.interface
                ));
            }
        }
    }
    let has_workspace_exec = requires_workspace_exec(requires);
    for entry in entries {
        let effective = match entry.exposure {
            Some(narrowed) => group_exposure.intersect(narrowed).ok_or_else(|| {
                format!(
                    "capability '{group_name}__{}' has disjoint exposure",
                    entry.name
                )
            })?,
            None => group_exposure,
        };
        if entry.surface.is_cli_only() {
            if effective != AgentExposure::Bot {
                return Err(format!(
                    "capability '{group_name}__{}' with surface 'cli_only' must have effective Bot-only exposure (got '{effective}')",
                    entry.name
                ));
            }
            if !has_workspace_exec {
                return Err(format!(
                    "capability '{group_name}__{}' with surface 'cli_only' requires group.requires to include 'workspace@1.0' with operation 'exec'",
                    entry.name
                ));
            }
        }
    }
    Ok(())
}

/// Reserved top-level `om-call` subcommand names that no group alias may collide with.
const RESERVED_CLI_GROUP_ALIASES: &[&str] = &["list", "notify", "help", KERNEL_GROUP_NAME];

fn is_reserved_cli_alias(candidate: &str) -> bool {
    RESERVED_CLI_GROUP_ALIASES.contains(&candidate)
        || KERNEL_BUILTIN_CAPABILITIES.contains(&candidate)
}

/// Derives deterministic, collision-free short CLI aliases for a set of mounted non-kernel groups
/// (`group_name -> alias`) shared identically by `kernel` prompt rendering and `om-call`.
///
/// Precedence (rejecting any alias colliding with reserved names or another group's raw name):
/// 1. `interface.name()` when unique across all groups in `groups`, not reserved, and not equal to
///    any other group's raw name.
/// 2. `group_name.strip_prefix("ext_")` when unique across remaining groups, not reserved, not
///    already assigned, and not equal to any other group's raw name.
/// 3. Full `group_name` (guaranteed globally unique against all aliases and raw names).
#[must_use]
pub fn derive_cli_group_aliases<'a>(
    groups: impl IntoIterator<Item = (&'a str, Option<&'a crate::InterfaceContract>)>,
) -> std::collections::BTreeMap<String, String> {
    let deduped: std::collections::BTreeMap<&str, Option<&crate::InterfaceContract>> = groups
        .into_iter()
        .filter(|(name, _)| *name != KERNEL_GROUP_NAME)
        .collect();
    let all_raw_names: std::collections::HashSet<&str> = deduped.keys().copied().collect();

    let mut iface_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for iface in deduped.values().flatten() {
        *iface_counts.entry(iface.name()).or_insert(0) += 1;
    }

    let mut primary: Vec<(&str, Option<String>)> = Vec::with_capacity(deduped.len());
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (&name, &iface) in &deduped {
        let chosen = iface
            .map(crate::InterfaceContract::name)
            .filter(|&iface_name| {
                iface_counts.get(iface_name).copied().unwrap_or(0) == 1
                    && !is_reserved_cli_alias(iface_name)
                    && (iface_name == name || !all_raw_names.contains(iface_name))
            })
            .map(str::to_owned);
        if let Some(ref alias) = chosen {
            used.insert(alias.clone());
        }
        primary.push((name, chosen));
    }

    let mut stripped_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for (name, chosen) in &primary {
        if chosen.is_none() {
            let stripped = name.strip_prefix("ext_").unwrap_or(name);
            *stripped_counts.entry(stripped).or_insert(0) += 1;
        }
    }

    let mut aliases = std::collections::BTreeMap::new();
    for (name, chosen) in primary {
        let alias = if let Some(a) = chosen {
            a
        } else {
            let stripped = name.strip_prefix("ext_").unwrap_or(name);
            if stripped_counts.get(stripped).copied().unwrap_or(0) == 1
                && !is_reserved_cli_alias(stripped)
                && !used.contains(stripped)
                && (stripped == name || !all_raw_names.contains(stripped))
            {
                used.insert(stripped.to_owned());
                stripped.to_owned()
            } else {
                used.insert(name.to_owned());
                name.to_owned()
            }
        };
        aliases.insert(name.to_owned(), alias);
    }
    aliases
}

/// Formats a Bot capability invocation command fragment for `om-call` (e.g. `"minecraft query"`
/// for an external group or `"talk"` for a kernel built-in).
#[must_use]
pub fn format_cli_capability_command(group_alias: Option<&str>, raw_tool_name: &str) -> String {
    match group_alias.map(str::trim).filter(|s| !s.is_empty()) {
        Some(alias) => format!("{alias} {raw_tool_name}"),
        None => raw_tool_name.to_owned(),
    }
}

fn format_scalar_arg(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        _ => None,
    }
}

fn format_non_empty_scalar_arg(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        _ => None,
    }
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
