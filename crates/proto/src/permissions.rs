// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical access-control masks, single-source reserved namespace/ID registries,
//! least-privilege extension permission sets (`UpcallKind`, `SyscallScope`, `ExtensionPermissions`),
//! and bearer token authorization metadata (`TokenPolicy`, `TokenSummary`).

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize as _;

use crate::actor::Actor;
use crate::contract::InterfaceContract;
use crate::hook::HookPoint;
use crate::id::{ExtensionId, SourceId};

/// Maximum ASCII length of a canonical [`ExtensionId`] or Control Plane namespace (`1..=30`).
pub const MAX_EXTENSION_ID_LEN: usize = 30;

/// Maximum ASCII length of a registered Control Plane namespace (`1..=30`).
pub const MAX_CONTROL_NAMESPACE_LEN: usize = 30;

/// Maximum ASCII length of a Control Plane action suffix (`1..=64`).
pub const MAX_CONTROL_ACTION_LEN: usize = 64;

/// Canonical Control Plane namespace mounted by `apps/server` for read-only host diagnostics.
pub const HOST_CONTROL_NAMESPACE: &str = "host";

/// Built-in kernel and host Control Plane namespaces that extensions may never claim or shadow.
pub const RESERVED_CONTROL_NAMESPACES: &[&str] = &[
    "status",
    "config",
    "slot",
    "skill",
    "signal",
    "control",
    "model",
    "capability",
    "hook",
    "timeline",
    "inference",
    "secret",
    "metrics",
    "usage",
    "trace",
    "blob",
    "state",
    "bot",
    "event",
    "token",
    "identity",
    "pair",
    "ext",
    "oracle",
    "host",
];

/// Built-in `om` CLI subcommands and aliases that extensions may never shadow via `om-<id>`.
pub const RESERVED_CLI_COMMANDS: &[&str] = &[
    "chat",
    "ask",
    "status",
    "pair",
    "machine",
    "machines",
    "bot",
    "slot",
    "skill",
    "signal",
    "capability",
    "cap",
    "model",
    "config",
    "control",
    "identity",
    "token",
    "usage",
    "events",
    "timeline",
    "host",
    "state",
    "trace",
    "hook",
    "ext",
    "extension",
    "extensions",
    "blob",
    "help",
];

/// Additional core/system identifiers reserved against colliding with extension IDs or secret namespaces.
pub const RESERVED_SYSTEM_IDS: &[&str] = &[
    "kernel", "default", "oracle", "system", "local", "remote", "core", "node", "cli", "host",
];

/// Returns `true` when `id` collides with any built-in Control Plane namespace, `om` CLI command,
/// or reserved system identifier.
#[inline]
#[must_use]
pub fn is_reserved_extension_id(id: &str) -> bool {
    RESERVED_CONTROL_NAMESPACES.contains(&id)
        || RESERVED_CLI_COMMANDS.contains(&id)
        || RESERVED_SYSTEM_IDS.contains(&id)
}

/// Returns `true` when `namespace` has valid secret-vault namespace syntax
/// (`1..=30` lowercase ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`,
/// containing no consecutive `--` and no `_`).
///
/// Unlike [`is_valid_extension_id`], this permits host-reserved internal vault namespaces such as
/// `"oracle"`, while Control Plane `secret.*` RPCs enforce [`is_valid_extension_id`] so host vaults
/// remain unreachable to extensions and generic `secret.*` callers.
#[inline]
#[must_use]
pub fn is_valid_secret_namespace(namespace: &str) -> bool {
    let bytes = namespace.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_EXTENSION_ID_LEN {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if namespace.contains("--") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Returns `true` when `id` is a valid non-reserved kebab-case extension identifier
/// (`1..=30` lowercase ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`,
/// containing no consecutive `--` and no `_`).
#[inline]
#[must_use]
pub fn is_valid_extension_id(id: &str) -> bool {
    is_valid_secret_namespace(id) && !is_reserved_extension_id(id)
}

/// Returns `true` when `namespace` is `1..=30` lowercase ASCII `[a-z0-9-]` (starting with `[a-z]`,
/// ending with `[a-z0-9]`, no `--`) and not a reserved built-in Control Plane namespace.
#[inline]
#[must_use]
pub fn is_valid_control_namespace(namespace: &str) -> bool {
    is_valid_secret_namespace(namespace) && !RESERVED_CONTROL_NAMESPACES.contains(&namespace)
}

/// Returns `true` when `interface` is a valid Control Plane service interface family identifier
/// (`1..=30` lowercase ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`, no `--`).
///
/// Unlike [`is_valid_control_namespace`], interface names are orthogonal to routing namespaces and
/// describe protocol families such as `"workspace"`, `"browser"`, `"mcp"`, `"memory"`, or `"scheduler"`.
#[inline]
#[must_use]
pub fn is_valid_control_interface(interface: &str) -> bool {
    is_valid_secret_namespace(interface)
}

/// Resolves the canonical Control Plane namespace for an extension instance from its authenticated
/// [`SourceId`] (`"ext:<id>"` -> `"<id>"`), applying an optional explicit override.
///
/// - When `override_ns` is supplied, validates syntax and non-reservedness via
///   [`is_valid_control_namespace`], and for `"ext:<id>"` sources enforces single-source ownership
///   (`ns == <id>` or `ns.starts_with("<id>-")`).
/// - When `override_ns` is omitted, derives `"<id>"` from `"ext:<id>"` (enabling zero-config
///   multi-instance deployments such as `ext:workspace-macbook` -> `"workspace-macbook"`), or
///   validates and returns `default_ns` for non-`"ext:*"` full-peer sources.
pub fn resolve_extension_control_namespace(
    source_id: &SourceId,
    override_ns: Option<&str>,
    default_ns: &str,
) -> Result<String, String> {
    let ext_id = source_id.extension_id();
    let candidate = match override_ns {
        Some(explicit) => explicit.trim(),
        None => match &ext_id {
            Some(id) => return Ok(id.as_str().to_owned()),
            None => default_ns.trim(),
        },
    };
    if !is_valid_control_namespace(candidate) {
        return Err(format!(
            "invalid or reserved control namespace '{candidate}' (must be 1..=30 lowercase ASCII [a-z0-9-] without '--' or reserved kernel names)"
        ));
    }
    if let Some(id) = ext_id {
        let prefix = format!("{id}-");
        if candidate != id.as_str() && !candidate.starts_with(&prefix) {
            return Err(format!(
                "control namespace '{candidate}' must equal '{id}' or start with '{prefix}' for source '{source_id}'"
            ));
        }
    }
    Ok(candidate.to_owned())
}

/// Returns `true` when `action` is a valid Control Plane action suffix (`1..=64` ASCII
/// `[a-z0-9._-]`, starting and ending with `[a-z0-9]`, containing no `".."`).
#[inline]
#[must_use]
pub fn is_valid_control_action(action: &str) -> bool {
    let bytes = action.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CONTROL_ACTION_LEN {
        return false;
    }
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit())
        || !(last.is_ascii_lowercase() || last.is_ascii_digit())
    {
        return false;
    }
    if action.contains("..") {
        return false;
    }
    bytes.iter().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'_' || *b == b'-'
    })
}

/// Returns `true` when `pattern` is a valid non-core cross-extension Control Plane call grant:
/// - `"*"` (all non-reserved extension Control Plane namespaces; never matches kernel built-ins)
/// - `"<namespace>.*"` (all actions on a single non-reserved extension namespace)
/// - `"<namespace>.<action>"` (one exact action on a non-reserved extension namespace)
#[inline]
#[must_use]
pub fn is_valid_control_call_pattern(pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Some((ns, action)) = pattern.split_once('.') else {
        return false;
    };
    if !is_valid_control_namespace(ns) {
        return false;
    }
    action == "*" || is_valid_control_action(action)
}

/// Canonical manifest template token representing an extension's host-assigned local mount
/// [`ExtensionId`] (`"$self"` or `"$self-<suffix>"`).
pub const SELF_NAMESPACE_TOKEN: &str = "$self";

/// Returns `true` when `template` is a valid instance-relative self-owned namespace template in
/// `extension.toml` (`"$self"` or `"$self-<suffix>"`).
///
/// Enforcing template-only self namespaces inside manifests guarantees every extension is safe
/// under multi-instance `--as <id>` mounting by construction.
#[must_use]
pub fn is_valid_self_namespace_template(template: &str) -> bool {
    if template == SELF_NAMESPACE_TOKEN {
        return true;
    }
    let Some(suffix) = template.strip_prefix("$self-") else {
        return false;
    };
    let bytes = suffix.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CONTROL_NAMESPACE_LEN.saturating_sub(2) {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if suffix.contains("--") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Resolves an instance-relative `"$self"` / `"$self-<suffix>"` namespace template against a
/// concrete mounted `instance_id`, validating that the bound namespace stays non-reserved and
/// within [`MAX_CONTROL_NAMESPACE_LEN`].
pub fn resolve_self_namespace_template(
    template: &str,
    instance_id: &ExtensionId,
) -> Result<String, String> {
    if !is_valid_self_namespace_template(template) {
        return Err(format!(
            "invalid self-namespace template '{template}' (expected '$self' or '$self-<suffix>')"
        ));
    }
    let bound = if template == SELF_NAMESPACE_TOKEN {
        instance_id.as_str().to_owned()
    } else {
        let suffix = template.strip_prefix("$self-").unwrap_or("");
        format!("{instance_id}-{suffix}")
    };
    if !is_valid_control_namespace(&bound) {
        return Err(format!(
            "resolved namespace '{bound}' from template '{template}' for extension '{instance_id}' exceeds {MAX_CONTROL_NAMESPACE_LEN} characters or is reserved"
        ));
    }
    Ok(bound)
}

/// Parses a cross-extension interface-level Control Plane call grant:
/// - `"<interface>@<major>"` -> `(interface, major, None)` (all actions on that interface major)
/// - `"<interface>@<major>.<action>"` -> `(interface, major, Some(action))` (one exact action)
pub fn parse_control_call_interface_pattern(
    pattern: &str,
) -> Result<(&str, u32, Option<&str>), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed != pattern {
        return Err("control_call_interfaces entry must be non-empty and trimmed".to_owned());
    }
    let Some((iface, rest)) = trimmed.split_once('@') else {
        return Err(format!(
            "invalid control_call_interfaces pattern '{pattern}' (expected '<interface>@<major>' or '<interface>@<major>.<action>')"
        ));
    };
    if !is_valid_control_interface(iface) || RESERVED_CONTROL_NAMESPACES.contains(&iface) {
        return Err(format!(
            "invalid or reserved interface name '{iface}' in control_call_interfaces pattern '{pattern}'"
        ));
    }
    let (major_s, action) = match rest.split_once('.') {
        Some((m, a)) => (m, Some(a)),
        None => (rest, None),
    };
    if major_s.is_empty()
        || !major_s.bytes().all(|b| b.is_ascii_digit())
        || (major_s.len() > 1 && major_s.starts_with('0'))
    {
        return Err(format!(
            "invalid major version '{major_s}' in control_call_interfaces pattern '{pattern}'"
        ));
    }
    let major = major_s.parse::<u32>().map_err(|_| {
        format!(
            "major version '{major_s}' overflows u32 in control_call_interfaces pattern '{pattern}'"
        )
    })?;
    if let Some(act) = action
        && (!is_valid_control_action(act)
            || !act.as_bytes().first().is_some_and(u8::is_ascii_lowercase))
    {
        return Err(format!(
            "invalid action '{act}' in control_call_interfaces pattern '{pattern}' (use '<interface>@<major>' without minor version, or '<interface>@<major>.<action>' starting with [a-z])"
        ));
    }
    Ok((iface, major, action))
}

/// Returns `true` when `pattern` is a valid `control_call_interfaces` grant
/// (`"<interface>@<major>"` or `"<interface>@<major>.<action>"`).
#[inline]
#[must_use]
pub fn is_valid_control_call_interface_pattern(pattern: &str) -> bool {
    parse_control_call_interface_pattern(pattern).is_ok()
}

/// Returns `true` when `namespace` is a valid non-reserved custom Signal Bus namespace
/// (same syntax as [`is_valid_control_namespace`] and never colliding with [`RESERVED_SYSTEM_IDS`]).
#[inline]
#[must_use]
pub fn is_valid_signal_namespace(namespace: &str) -> bool {
    is_valid_control_namespace(namespace) && !RESERVED_SYSTEM_IDS.contains(&namespace)
}

/// Returns `true` when `name` is a valid non-reserved custom signal name (`"<namespace>.<event>"`).
#[inline]
#[must_use]
pub fn is_valid_signal_name(name: &str) -> bool {
    let Some((ns, event)) = name.split_once('.') else {
        return false;
    };
    is_valid_signal_namespace(ns) && is_valid_control_action(event)
}

/// Returns `true` when `pattern` is a valid custom signal subscription pattern:
/// - `"*"` (matches all custom signals)
/// - `"<namespace>.*"` or `"<namespace>.<subpath>.*"` (segment-boundary prefix match)
/// - `"<namespace>.<event>"` (exact match)
#[inline]
#[must_use]
pub fn is_valid_signal_pattern(pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        if let Some((ns, subpath)) = prefix.split_once('.') {
            return is_valid_signal_namespace(ns) && is_valid_control_action(subpath);
        }
        return is_valid_signal_namespace(prefix);
    }
    is_valid_signal_name(pattern)
}

/// Returns `true` when a validated custom signal `name` matches subscription `pattern`.
#[inline]
#[must_use]
pub fn signal_pattern_matches(pattern: &str, name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.') && rest.len() > 1);
    }
    pattern == name
}

/// Three-plane authorization mask shared across tokens, pairing policies, pairing tickets,
/// and paired client machine profiles.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaneAccess {
    /// Grants Data Plane WebSocket access (`WS /v1/data`).
    #[serde(default)]
    pub data: bool,
    /// Grants Control Plane RPC and raw blob access (`POST /v1/control`, `/v1/blobs`).
    #[serde(default)]
    pub control: bool,
    /// Grants Extension Plane WebSocket access (`WS /v1/extension`) for local and remote extensions.
    #[serde(default)]
    pub extension: bool,
}

impl PlaneAccess {
    /// Full three-plane peer access (Data + Control + Extension).
    pub const FULL: Self = Self {
        data: true,
        control: true,
        extension: true,
    };

    /// Conversational Data Plane access only.
    pub const DATA_ONLY: Self = Self {
        data: true,
        control: false,
        extension: false,
    };

    /// Administrative Control Plane access only.
    pub const CONTROL_ONLY: Self = Self {
        data: false,
        control: true,
        extension: false,
    };

    /// Scoped Extension + Control Plane mask bound to an explicit [`ExtensionPermissions`] policy.
    pub const EXTENSION: Self = Self {
        data: false,
        control: true,
        extension: true,
    };

    /// Serde default helper returning [`PlaneAccess::FULL`] for open peer pairing requests.
    #[inline]
    #[must_use]
    pub const fn full() -> Self {
        Self::FULL
    }

    /// Returns `true` when zero planes are enabled.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.data && !self.control && !self.extension
    }

    /// Returns `true` when every plane granted by `other` is also granted by `self`
    /// (monotonic privilege-attenuation subset check).
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (!other.data || self.data)
            && (!other.control || self.control)
            && (!other.extension || self.extension)
    }
}

impl fmt::Display for PlaneAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (enabled, name) in [
            (self.data, "data"),
            (self.control, "control"),
            (self.extension, "extension"),
        ] {
            if enabled {
                if !first {
                    f.write_str(",")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        if first {
            f.write_str("none")?;
        }
        Ok(())
    }
}

/// Extension Plane Upcall slot granted to an extension token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpcallKind {
    /// Register [`crate::capability::CapabilityGroup`] tools.
    Capability,
    /// Mount ephemeral session-scoped remote [`crate::skill::RemoteSkillSpec`] trees.
    Skill,
    /// Register synchronous boundary hooks on allowed [`HookPoint`]s.
    Hook,
    /// Subscribe to asynchronous [`crate::signal::Signal`] streams on the unified Signal Bus.
    Signal,
    /// Register allowed Control Plane `<namespace>.*` handlers.
    Control,
}

impl UpcallKind {
    /// All canonical Upcall slots in deterministic display order.
    pub const ALL: [Self; 5] = [
        Self::Capability,
        Self::Skill,
        Self::Hook,
        Self::Signal,
        Self::Control,
    ];

    /// Stable lowercase label matching serde and `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Skill => "skill",
            Self::Hook => "hook",
            Self::Signal => "signal",
            Self::Control => "control",
        }
    }
}

impl fmt::Display for UpcallKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Least-privilege host Syscall scope granted to an extension token over the Control Plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyscallScope {
    /// Auto-scoped `state.*` KV (`ext:<id>:*`) and `BlobStore` operations.
    Storage,
    /// Write-only `timeline.submit` and own-scoped `timeline.cancel` on `ext:<id>` and `ext:<id>:*` sub-channels.
    TimelineSubmit,
    /// Read-only `event.list` and `bot.{roster,get,query}`.
    TimelineRead,
    /// Passive immutable tape append (`event.append`) on owned `channel:<ext_id>[:*]` streams and attributed `foreground` facts (never wakes Foreground).
    TimelineAppend,
    /// Global specialist Bot lifecycle & messaging (`bot.{roster,get,query,spawn,patch,talk,stop,close}`)
    /// plus reading events on extension-owned Bot timelines (`event.list("bot:<own_id>")`).
    BotControl,
    /// Auto-scoped `slot.{list,put,delete}` (`ext:<id>:*`) prompt slot operations.
    Prompt,
    /// Controlled `inference.generate` calls via kernel `Oracle`.
    Inference,
    /// Auto-scoped `secret.{get,set,delete,list_keys}` host `0600` vault operations.
    Secrets,
    /// Domain-separated HSM signing (`identity.sign`) under the host's active Ed25519 identity key.
    IdentitySign,
    /// Cloud-authoritative Skill catalog mutations (`skill.{put,delete}`).
    Skills,
}

impl SyscallScope {
    /// All canonical Syscall scopes in deterministic display order.
    pub const ALL: [Self; 10] = [
        Self::Storage,
        Self::TimelineSubmit,
        Self::TimelineRead,
        Self::TimelineAppend,
        Self::BotControl,
        Self::Prompt,
        Self::Inference,
        Self::Secrets,
        Self::IdentitySign,
        Self::Skills,
    ];

    /// Stable lowercase label matching serde and `extension.toml`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Storage => "storage",
            Self::TimelineSubmit => "timeline_submit",
            Self::TimelineRead => "timeline_read",
            Self::TimelineAppend => "timeline_append",
            Self::BotControl => "bot_control",
            Self::Prompt => "prompt",
            Self::Inference => "inference",
            Self::Secrets => "secrets",
            Self::IdentitySign => "identity_sign",
            Self::Skills => "skills",
        }
    }
}

impl fmt::Display for SyscallScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Least-privilege permission boundary bound to an extension token.
///
/// Full operator and paired-device tokens omit this field (`None`), whereas host-supervised and
/// scoped remote extension tokens enforce strict Upcall registration whitelists, Syscall scopes,
/// and `ext:<extension_id>:` namespace isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionPermissions {
    /// Canonical extension identifier enforcing `ext:<extension_id>:` isolation.
    pub extension_id: ExtensionId,
    /// Allowed Upcall registration slots.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub upcalls: BTreeSet<UpcallKind>,
    /// Allowed host Syscall scopes.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub syscalls: BTreeSet<SyscallScope>,
    /// Allowed synchronous hook boundary points when [`UpcallKind::Hook`] is granted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hook_points: BTreeSet<HookPoint>,
    /// Allowed Control Plane namespaces this extension may register when [`UpcallKind::Control`] is granted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_provide: BTreeSet<String>,
    /// Allowed external non-reserved Control Plane RPC patterns this extension may invoke
    /// (`"*"`, `"<ns>.*"`, or `"<ns>.<action>"`). Strictly disjoint from kernel reserved namespaces.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_call: BTreeSet<String>,
    /// Allowed external non-reserved Control Plane interface grants decoupled from instance names
    /// (`"<interface>@<major>"` or `"<interface>@<major>.<action>"`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_call_interfaces: BTreeSet<String>,
    /// Allowed non-reserved custom signal namespaces this extension may emit via `"signal.emit"`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub signal_emit: BTreeSet<String>,
    /// Optional `inference.generate` model allowlist when [`SyscallScope::Inference`] is granted
    /// (empty = any configured model route/ID permitted).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub inference_models: BTreeSet<String>,
}

impl ExtensionPermissions {
    /// Creates a minimal zero-permission boundary for `extension_id`.
    #[must_use]
    pub fn minimal(extension_id: ExtensionId) -> Self {
        Self {
            extension_id,
            upcalls: BTreeSet::new(),
            syscalls: BTreeSet::new(),
            hook_points: BTreeSet::new(),
            control_provide: BTreeSet::new(),
            control_call: BTreeSet::new(),
            control_call_interfaces: BTreeSet::new(),
            signal_emit: BTreeSet::new(),
            inference_models: BTreeSet::new(),
        }
    }

    /// Canonical key/slot prefix enforced for this extension (`"ext:<extension_id>:"`).
    #[must_use]
    pub fn key_prefix(&self) -> String {
        self.extension_id.state_prefix()
    }

    /// Returns `true` when `upcall` is granted.
    #[inline]
    #[must_use]
    pub fn allows_upcall(&self, upcall: UpcallKind) -> bool {
        self.upcalls.contains(&upcall)
    }

    /// Returns `true` when `scope` is granted.
    #[inline]
    #[must_use]
    pub fn allows_syscall(&self, scope: SyscallScope) -> bool {
        self.syscalls.contains(&scope)
    }

    /// Returns `true` when this extension is authorized to register hooks at `point`.
    #[inline]
    #[must_use]
    pub fn allows_hook_point(&self, point: HookPoint) -> bool {
        self.allows_upcall(UpcallKind::Hook) && self.hook_points.contains(&point)
    }

    /// Returns `true` when this extension is authorized to provide Control Plane `namespace`.
    #[inline]
    #[must_use]
    pub fn allows_control_provide(&self, namespace: &str) -> bool {
        self.allows_upcall(UpcallKind::Control) && self.control_provide.contains(namespace)
    }

    /// Returns `true` when this extension is authorized to call non-reserved Control Plane `op`
    /// (`"<namespace>.<action>"`) via an explicit `control_call` grant (`"*"`, `"<ns>.*"`, or
    /// `"<ns>.<action>"`).
    ///
    /// Self-calls into an extension's own `control_provide` namespace are intentionally never
    /// implicitly granted; an extension invokes its own handlers in-process rather than over HTTP.
    #[inline]
    #[must_use]
    pub fn allows_control_call(&self, op: &str) -> bool {
        let Some((namespace, action)) = op.split_once('.') else {
            return false;
        };
        if !is_valid_control_namespace(namespace) || !is_valid_control_action(action) {
            return false;
        }
        self.control_call.contains("*")
            || self.control_call.contains(op)
            || self.control_call.contains(&format!("{namespace}.*"))
    }

    /// Returns `true` when this extension holds a [`Self::control_call_interfaces`] grant
    /// authorizing `action` on a service exposing `interface` (`<iface>@<major>` or
    /// `<iface>@<major>.<action>`).
    #[must_use]
    pub fn allows_control_call_interface(
        &self,
        interface: &InterfaceContract,
        action: &str,
    ) -> bool {
        if !is_valid_control_action(action) {
            return false;
        }
        let major_grant = format!("{}@{}", interface.name(), interface.version().major);
        let action_grant = format!("{major_grant}.{action}");
        self.control_call_interfaces.contains(&major_grant)
            || self.control_call_interfaces.contains(&action_grant)
    }

    /// Returns `true` when this extension is authorized to subscribe to transcript-carrying
    /// Signal Bus topics (`SignalTopic::Events` or `SignalTopic::Stream`).
    #[inline]
    #[must_use]
    pub fn allows_signal_transcript(&self) -> bool {
        self.allows_upcall(UpcallKind::Signal) && self.allows_syscall(SyscallScope::TimelineRead)
    }

    /// Validates all semantic invariants of this permission boundary (single source of truth shared
    /// by `extension.toml` manifest parsing and Control Plane `token.create` / `TokenStore` loading).
    pub fn validate(&self) -> Result<(), String> {
        let ext_id = &self.extension_id;
        let has_hook = self.upcalls.contains(&UpcallKind::Hook);
        if has_hook && self.hook_points.is_empty() {
            return Err(
                "permissions.upcalls containing 'hook' requires at least one entry in hook_points"
                    .to_owned(),
            );
        }
        if !has_hook && !self.hook_points.is_empty() {
            return Err(
                "permissions.hook_points must be empty unless 'hook' is listed in upcalls"
                    .to_owned(),
            );
        }
        let has_control = self.upcalls.contains(&UpcallKind::Control);
        if has_control && self.control_provide.is_empty() {
            return Err(
                "permissions.upcalls containing 'control' requires at least one entry in control_provide"
                    .to_owned(),
            );
        }
        if !has_control && !self.control_provide.is_empty() {
            return Err(
                "permissions.control_provide must be empty unless 'control' is listed in upcalls"
                    .to_owned(),
            );
        }
        let prefix = format!("{ext_id}-");
        for ns in &self.control_provide {
            if !is_valid_control_namespace(ns) {
                return Err(format!(
                    "invalid or reserved control namespace '{ns}' in permissions.control_provide"
                ));
            }
            if ns != ext_id.as_str() && !ns.starts_with(&prefix) {
                return Err(format!(
                    "control namespace '{ns}' must equal extension.id '{ext_id}' or start with '{prefix}'"
                ));
            }
        }
        for pattern in &self.control_call {
            if !is_valid_control_call_pattern(pattern) {
                return Err(format!(
                    "invalid or reserved control call pattern '{pattern}' in permissions.control_call (expected '*', '<ns>.*', or '<ns>.<action>' on non-reserved namespaces)"
                ));
            }
        }
        for pattern in &self.control_call_interfaces {
            parse_control_call_interface_pattern(pattern)?;
        }
        for ns in &self.signal_emit {
            if !is_valid_signal_namespace(ns) {
                return Err(format!(
                    "invalid or reserved signal namespace '{ns}' in permissions.signal_emit"
                ));
            }
            if ns != ext_id.as_str() && !ns.starts_with(&prefix) {
                return Err(format!(
                    "signal namespace '{ns}' must equal extension.id '{ext_id}' or start with '{prefix}'"
                ));
            }
        }
        let has_inference = self.syscalls.contains(&SyscallScope::Inference);
        if !has_inference && !self.inference_models.is_empty() {
            return Err(
                "permissions.inference_models must be empty unless 'inference' is listed in syscalls"
                    .to_owned(),
            );
        }
        for model in &self.inference_models {
            let trimmed = model.trim();
            if trimmed.is_empty()
                || trimmed != model
                || trimmed.len() > 128
                || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(format!(
                    "invalid model identifier '{model}' in permissions.inference_models"
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` when this extension is authorized to emit custom signal `name`
    /// (`"<namespace>.<event>"`) under one of its granted [`Self::signal_emit`] namespaces.
    #[inline]
    #[must_use]
    pub fn allows_signal_emit(&self, name: &str) -> bool {
        let Some((namespace, _)) = name.split_once('.') else {
            return false;
        };
        is_valid_signal_name(name) && self.signal_emit.contains(namespace)
    }

    /// Returns `true` when this extension is authorized to invoke `model` via `inference.generate`.
    ///
    /// When `inference_models` is empty, any configured model route/ID is permitted.
    /// When non-empty, only the explicitly listed model routes/IDs are permitted.
    #[inline]
    #[must_use]
    pub fn allows_inference_model(&self, model: &str) -> bool {
        self.allows_syscall(SyscallScope::Inference)
            && (self.inference_models.is_empty() || self.inference_models.contains(model))
    }
}

/// Structured privilege diff computed between an installed extension's current manifest and a
/// candidate upgrade manifest across all 9 least-privilege boundary dimensions.
///
/// Any non-empty addition or broadening (`has_escalation() == true`) blocks silent hot upgrades
/// inside `oms` until the operator explicitly confirms `approve_permissions: true` pinned to
/// `expected_manifest_sha256`.
// Source: Chrome Extensions Permission Warnings — https://developer.chrome.com/docs/extensions/develop/concepts/permission-warnings
// Derived: pure bugfix upgrades without new privileges proceed seamlessly while privilege expansions
// require explicit human confirmation bound to the exact manifest digest.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDiff {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_upcalls: BTreeSet<UpcallKind>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_upcalls: BTreeSet<UpcallKind>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_syscalls: BTreeSet<SyscallScope>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_syscalls: BTreeSet<SyscallScope>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_hook_points: BTreeSet<HookPoint>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_hook_points: BTreeSet<HookPoint>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_control_provide: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_control_provide: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_control_call: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_control_call: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_control_call_interfaces: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_control_call_interfaces: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_signal_emit: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_signal_emit: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_inference_models: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_inference_models: BTreeSet<String>,
    /// `true` when a previously restricted `inference_models` allowlist became unrestricted (`[]`)
    /// while `SyscallScope::Inference` is granted.
    #[serde(default)]
    pub inference_models_unrestricted: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub added_pass_env: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub removed_pass_env: BTreeSet<String>,
}

impl PermissionDiff {
    /// Computes the deterministic [`PermissionDiff`] from `(old_perms, old_pass_env)` to
    /// `(new_perms, new_pass_env)`.
    #[must_use]
    pub fn compute(
        old_perms: &ExtensionPermissions,
        old_pass_env: &[String],
        new_perms: &ExtensionPermissions,
        new_pass_env: &[String],
    ) -> Self {
        let old_env: BTreeSet<String> = old_pass_env.iter().cloned().collect();
        let new_env: BTreeSet<String> = new_pass_env.iter().cloned().collect();

        // Handling `inference_models` allowlist semantics:
        // empty allowlist = unrestricted (broadest); non-empty = restricted allowlist.
        let old_inf = old_perms.allows_syscall(SyscallScope::Inference);
        let new_inf = new_perms.allows_syscall(SyscallScope::Inference);
        let inference_models_unrestricted = new_inf
            && new_perms.inference_models.is_empty()
            && (!old_inf || !old_perms.inference_models.is_empty());
        let added_inference_models = if new_inf && !new_perms.inference_models.is_empty() {
            if old_inf && old_perms.inference_models.is_empty() {
                // Narrowing from unrestricted to an explicit allowlist is NOT an escalation.
                BTreeSet::new()
            } else {
                new_perms
                    .inference_models
                    .difference(&old_perms.inference_models)
                    .cloned()
                    .collect()
            }
        } else {
            BTreeSet::new()
        };
        let removed_inference_models = if old_inf {
            old_perms
                .inference_models
                .difference(&new_perms.inference_models)
                .cloned()
                .collect()
        } else {
            BTreeSet::new()
        };

        Self {
            added_upcalls: new_perms
                .upcalls
                .difference(&old_perms.upcalls)
                .copied()
                .collect(),
            removed_upcalls: old_perms
                .upcalls
                .difference(&new_perms.upcalls)
                .copied()
                .collect(),
            added_syscalls: new_perms
                .syscalls
                .difference(&old_perms.syscalls)
                .copied()
                .collect(),
            removed_syscalls: old_perms
                .syscalls
                .difference(&new_perms.syscalls)
                .copied()
                .collect(),
            added_hook_points: new_perms
                .hook_points
                .difference(&old_perms.hook_points)
                .copied()
                .collect(),
            removed_hook_points: old_perms
                .hook_points
                .difference(&new_perms.hook_points)
                .copied()
                .collect(),
            added_control_provide: new_perms
                .control_provide
                .difference(&old_perms.control_provide)
                .cloned()
                .collect(),
            removed_control_provide: old_perms
                .control_provide
                .difference(&new_perms.control_provide)
                .cloned()
                .collect(),
            added_control_call: new_perms
                .control_call
                .difference(&old_perms.control_call)
                .cloned()
                .collect(),
            removed_control_call: old_perms
                .control_call
                .difference(&new_perms.control_call)
                .cloned()
                .collect(),
            added_control_call_interfaces: new_perms
                .control_call_interfaces
                .difference(&old_perms.control_call_interfaces)
                .cloned()
                .collect(),
            removed_control_call_interfaces: old_perms
                .control_call_interfaces
                .difference(&new_perms.control_call_interfaces)
                .cloned()
                .collect(),
            added_signal_emit: new_perms
                .signal_emit
                .difference(&old_perms.signal_emit)
                .cloned()
                .collect(),
            removed_signal_emit: old_perms
                .signal_emit
                .difference(&new_perms.signal_emit)
                .cloned()
                .collect(),
            added_inference_models,
            removed_inference_models,
            inference_models_unrestricted,
            added_pass_env: new_env.difference(&old_env).cloned().collect(),
            removed_pass_env: old_env.difference(&new_env).cloned().collect(),
        }
    }

    /// Returns `true` when the upgrade adds or broadens any privilege boundary.
    #[must_use]
    pub fn has_escalation(&self) -> bool {
        !self.added_upcalls.is_empty()
            || !self.added_syscalls.is_empty()
            || !self.added_hook_points.is_empty()
            || !self.added_control_provide.is_empty()
            || !self.added_control_call.is_empty()
            || !self.added_control_call_interfaces.is_empty()
            || !self.added_signal_emit.is_empty()
            || !self.added_inference_models.is_empty()
            || self.inference_models_unrestricted
            || !self.added_pass_env.is_empty()
    }

    /// Returns `true` when no permissions changed in either direction.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.has_escalation()
            && self.removed_upcalls.is_empty()
            && self.removed_syscalls.is_empty()
            && self.removed_hook_points.is_empty()
            && self.removed_control_provide.is_empty()
            && self.removed_control_call.is_empty()
            && self.removed_control_call_interfaces.is_empty()
            && self.removed_signal_emit.is_empty()
            && self.removed_inference_models.is_empty()
            && self.removed_pass_env.is_empty()
    }

    /// Formats concise human-readable summary lines describing added privileges for error messages.
    #[must_use]
    pub fn escalation_summary(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.added_upcalls.is_empty() {
            let items: Vec<&str> = self.added_upcalls.iter().map(|u| u.as_str()).collect();
            lines.push(format!("+upcalls: [{}]", items.join(", ")));
        }
        if !self.added_syscalls.is_empty() {
            let items: Vec<&str> = self.added_syscalls.iter().map(|s| s.as_str()).collect();
            lines.push(format!("+syscalls: [{}]", items.join(", ")));
        }
        if !self.added_hook_points.is_empty() {
            let items: Vec<&str> = self.added_hook_points.iter().map(|h| h.as_str()).collect();
            lines.push(format!("+hook_points: [{}]", items.join(", ")));
        }
        if !self.added_control_provide.is_empty() {
            let items: Vec<&str> = self
                .added_control_provide
                .iter()
                .map(String::as_str)
                .collect();
            lines.push(format!("+control_provide: [{}]", items.join(", ")));
        }
        if !self.added_control_call.is_empty() {
            let items: Vec<&str> = self.added_control_call.iter().map(String::as_str).collect();
            lines.push(format!("+control_call: [{}]", items.join(", ")));
        }
        if !self.added_control_call_interfaces.is_empty() {
            let items: Vec<&str> = self
                .added_control_call_interfaces
                .iter()
                .map(String::as_str)
                .collect();
            lines.push(format!("+control_call_interfaces: [{}]", items.join(", ")));
        }
        if !self.added_signal_emit.is_empty() {
            let items: Vec<&str> = self.added_signal_emit.iter().map(String::as_str).collect();
            lines.push(format!("+signal_emit: [{}]", items.join(", ")));
        }
        if self.inference_models_unrestricted {
            lines.push("+inference_models: unrestricted (*)".to_owned());
        } else if !self.added_inference_models.is_empty() {
            let items: Vec<&str> = self
                .added_inference_models
                .iter()
                .map(String::as_str)
                .collect();
            lines.push(format!("+inference_models: [{}]", items.join(", ")));
        }
        if !self.added_pass_env.is_empty() {
            let items: Vec<&str> = self.added_pass_env.iter().map(String::as_str).collect();
            lines.push(format!("+runtime.pass_env: [{}]", items.join(", ")));
        }
        lines
    }
}

/// Per-token authorization policy binding a bearer secret to a specific [`SourceId`],
/// [`PlaneAccess`], optional device label, and optional least-privilege [`ExtensionPermissions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPolicy {
    /// Authenticated `SourceId` bound to this token.
    pub source_id: SourceId,
    /// Three-plane authorization mask granted to this token.
    pub planes: PlaneAccess,
    /// Optional human-readable device label persisted in `TokenStore` (e.g. `"Eric's MacBook"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional least-privilege extension scope (`None` = full operator/device token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
}

impl TokenPolicy {
    /// Grants Data Plane access only for `source_id`.
    #[must_use]
    pub const fn data_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::DATA_ONLY,
            label: None,
            extension: None,
        }
    }

    /// Grants Control Plane access only for `source_id`.
    #[must_use]
    pub const fn control_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::CONTROL_ONLY,
            label: None,
            extension: None,
        }
    }

    /// Grants Data, Control, and Extension Plane access for `source_id`.
    #[must_use]
    pub const fn full(source_id: SourceId) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::FULL,
            label: None,
            extension: None,
        }
    }

    /// Creates a least-privilege extension token pinned authoritatively to
    /// `permissions.extension_id.source_id()` (`"ext:<id>"`) over [`PlaneAccess::EXTENSION`].
    #[must_use]
    pub fn extension(permissions: ExtensionPermissions) -> Self {
        let source_id = permissions.extension_id.source_id();
        Self {
            source_id,
            planes: PlaneAccess::EXTENSION,
            label: None,
            extension: Some(permissions),
        }
    }

    /// Attaches a trimmed human-readable device label to this policy (ignoring empty strings).
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        let raw = label.into();
        let trimmed = raw.trim();
        self.label = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }

    /// Attaches an explicit [`ExtensionPermissions`] scope to this policy, ensuring `planes` is
    /// [`PlaneAccess::EXTENSION`] and `source_id` matches `permissions.extension_id.source_id()`.
    #[must_use]
    pub fn with_extension_permissions(mut self, permissions: ExtensionPermissions) -> Self {
        self.source_id = permissions.extension_id.source_id();
        self.planes = PlaneAccess::EXTENSION;
        self.extension = Some(permissions);
        self
    }

    /// Validates all cross-field authorization invariants of this token policy (single source of
    /// truth shared across memory tokens, persisted tokens, `token.create`, `token.put`, and
    /// defense-in-depth Extension Plane authentication):
    ///
    /// - At least one plane must be granted.
    /// - Every scoped extension token (`extension: Some(perms)`) must use [`PlaneAccess::EXTENSION`],
    ///   bind `source_id` to `perms.extension_id.source_id()`, and satisfy [`ExtensionPermissions::validate`].
    /// - Any unscoped token (`extension: None`) granted Extension Plane access must be [`PlaneAccess::FULL`]
    ///   (machine-owner peer); unscoped non-full Extension Plane tokens are strictly forbidden.
    pub fn validate(&self) -> Result<(), String> {
        if self.planes.is_empty() {
            return Err("token policy must grant at least one plane permission".to_owned());
        }
        if let Some(perms) = &self.extension {
            if self.planes != PlaneAccess::EXTENSION {
                return Err(format!(
                    "scoped extension token must use planes '{}' (got '{}')",
                    PlaneAccess::EXTENSION,
                    self.planes
                ));
            }
            let expected = perms.extension_id.source_id();
            if self.source_id != expected {
                return Err(format!(
                    "extension token source_id '{}' must match canonical '{expected}'",
                    self.source_id
                ));
            }
            perms.validate()
        } else {
            if self.planes.extension && self.planes != PlaneAccess::FULL {
                return Err(format!(
                    "non-full extension plane token ('{}') must declare explicit ExtensionPermissions",
                    self.planes
                ));
            }
            Ok(())
        }
    }

    /// Converts this authenticated token policy into its unforgeable Control Plane [`Actor`].
    #[must_use]
    pub fn to_actor(&self) -> Actor {
        match &self.extension {
            Some(perms) => Actor::Extension {
                id: perms.extension_id.clone(),
            },
            None => Actor::Control {
                source_id: self.source_id.clone(),
            },
        }
    }
}

/// Maximum grace window in seconds when rotating a bearer token (`1 hour`).
pub const MAX_TOKEN_ROTATE_GRACE_SECS: u64 = 3600;

/// Maximum bearer token TTL in seconds (`10 years`).
pub const MAX_TOKEN_TTL_SECS: u64 = 10 * 365 * 24 * 3600;

/// Non-secret summary of an active bearer token returned by Control Plane `"token.list"`.
// hygiene: allow-debug-secret
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSummary {
    /// Stable identifier assigned when the token was minted or registered.
    pub id: String,
    /// `true` when persisted in `StateStore` (survives restart and revocable via `"token.revoke"`).
    pub persisted: bool,
    /// Authorization policy (`source_id`, `planes`, and `label`) bound to this token.
    pub policy: TokenPolicy,
    /// Optional creation timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// Optional most recent successful authentication timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    /// Optional expiration timestamp in Unix epoch milliseconds (`None` = non-expiring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// Request payload for Control Plane `"token.create"` (direct scoped bearer token issuance).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTokenRequest {
    /// Authoritative [`SourceId`] bound to the newly minted token.
    pub source_id: SourceId,
    /// Three-plane authorization mask granted to the newly minted token.
    #[serde(default = "PlaneAccess::full")]
    pub planes: PlaneAccess,
    /// Optional human-readable label identifying the client, script, or sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional time-to-live in seconds (`1..=MAX_TOKEN_TTL_SECS`; `None` = non-expiring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional least-privilege extension permission scope (`None` = standard device/operator token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionPermissions>,
}

impl CreateTokenRequest {
    /// Creates a least-privilege scoped extension token request bound to `permissions.extension_id`.
    #[must_use]
    pub fn extension(permissions: ExtensionPermissions) -> Self {
        Self {
            source_id: permissions.extension_id.source_id(),
            planes: PlaneAccess::EXTENSION,
            label: None,
            ttl_secs: None,
            extension: Some(permissions),
        }
    }
}

/// Response payload returned once by Control Plane `"token.create"` carrying the freshly minted secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedToken {
    /// Newly minted 256-bit bearer secret (zeroized on drop; redacted in `Debug`).
    pub token: String,
    /// Non-secret summary of the newly created token.
    pub summary: TokenSummary,
}

impl Drop for CreatedToken {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

impl fmt::Debug for CreatedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedToken")
            .field("token", &"[REDACTED]")
            .field("summary", &self.summary)
            .finish()
    }
}

/// Request payload for Control Plane `"token.rotate"` (atomic bearer secret rotation).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotateTokenRequest {
    /// Optional target persisted token ID (`None` rotates the caller's own authenticated token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Optional replacement time-to-live in seconds (`1..=MAX_TOKEN_TTL_SECS`; `None` = non-expiring).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional grace window in seconds (`0..=MAX_TOKEN_ROTATE_GRACE_SECS`) during which the previous
    /// secret remains valid before auto-expiring (`None` or `Some(0)` revokes immediately).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_secs: Option<u64>,
}

/// Response payload returned once by Control Plane `"token.rotate"`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotatedToken {
    /// Newly minted replacement 256-bit bearer secret (zeroized on drop; redacted in `Debug`).
    pub token: String,
    /// Non-secret summary of the newly created replacement token.
    pub summary: TokenSummary,
    /// Identifier of the rotated previous token.
    pub previous_id: String,
    /// Optional grace-window expiration timestamp for `previous_id` (`None` = revoked immediately).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_expires_at: Option<i64>,
}

impl Drop for RotatedToken {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

impl fmt::Debug for RotatedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RotatedToken")
            .field("token", &"[REDACTED]")
            .field("summary", &self.summary)
            .field("previous_id", &self.previous_id)
            .field("previous_expires_at", &self.previous_expires_at)
            .finish()
    }
}
