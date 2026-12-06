// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical access-control masks, single-source reserved namespace/ID registries,
//! least-privilege extension permission sets (`UpcallKind`, `SyscallScope`, `ExtensionPermissions`),
//! and bearer token authorization metadata (`TokenPolicy`, `TokenSummary`).

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::hook::HookPoint;
use crate::id::{ExtensionId, SourceId};

/// Maximum ASCII length of a canonical [`ExtensionId`] or Control Plane namespace (`1..=30`).
pub const MAX_EXTENSION_ID_LEN: usize = 30;

/// Maximum ASCII length of a registered Control Plane namespace (`1..=30`).
pub const MAX_CONTROL_NAMESPACE_LEN: usize = 30;

/// Built-in kernel and host Control Plane namespaces that extensions may never claim or shadow.
pub const RESERVED_CONTROL_NAMESPACES: &[&str] = &[
    "status",
    "config",
    "slot",
    "skill",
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
    "model",
    "config",
    "identity",
    "token",
    "usage",
    "events",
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

/// Returns `true` when `id` is a valid non-reserved kebab-case extension identifier
/// (`1..=30` lowercase ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`,
/// containing no consecutive `--` and no `_`).
#[inline]
#[must_use]
pub fn is_valid_extension_id(id: &str) -> bool {
    let bytes = id.as_bytes();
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
    if id.contains("--") {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return false;
    }
    !is_reserved_extension_id(id)
}

/// Returns `true` when `namespace` is `1..=30` lowercase ASCII `[a-z0-9-]` (starting with `[a-z]`,
/// ending with `[a-z0-9]`, no `--`) and not a reserved built-in Control Plane namespace.
#[inline]
#[must_use]
pub fn is_valid_control_namespace(namespace: &str) -> bool {
    let bytes = namespace.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_CONTROL_NAMESPACE_LEN {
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
        && !RESERVED_CONTROL_NAMESPACES.contains(&namespace)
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

    /// Extension Plane access only (local extensions and remote device nodes).
    pub const EXTENSION_ONLY: Self = Self {
        data: false,
        control: false,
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
    /// Subscribe to asynchronous read-only [`crate::observe::ObserveEvent`] streams.
    Observe,
    /// Register allowed Control Plane `<namespace>.*` handlers.
    Control,
}

impl UpcallKind {
    /// All canonical Upcall slots in deterministic display order.
    pub const ALL: [Self; 5] = [
        Self::Capability,
        Self::Skill,
        Self::Hook,
        Self::Observe,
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
            Self::Observe => "observe",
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
    /// Specialist Bot lifecycle & messaging (`bot.{roster,get,query,spawn,patch,talk,stop,close}`)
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
    pub const ALL: [Self; 9] = [
        Self::Storage,
        Self::TimelineSubmit,
        Self::TimelineRead,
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
    /// Allowed Control Plane namespaces when [`UpcallKind::Control`] is granted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_namespaces: BTreeSet<String>,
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
            control_namespaces: BTreeSet::new(),
            inference_models: BTreeSet::new(),
        }
    }

    /// Creates a full-Upcall, full-Syscall permission boundary for `extension_id` (primarily for tests).
    #[must_use]
    pub fn full_for(
        extension_id: ExtensionId,
        hook_points: impl IntoIterator<Item = HookPoint>,
        control_namespaces: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            extension_id,
            upcalls: UpcallKind::ALL.into_iter().collect(),
            syscalls: SyscallScope::ALL.into_iter().collect(),
            hook_points: hook_points.into_iter().collect(),
            control_namespaces: control_namespaces.into_iter().collect(),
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

    /// Returns `true` when this extension is authorized to register Control Plane `namespace`.
    #[inline]
    #[must_use]
    pub fn allows_control_namespace(&self, namespace: &str) -> bool {
        self.allows_upcall(UpcallKind::Control) && self.control_namespaces.contains(namespace)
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

    /// Grants Extension Plane access only for `source_id`.
    #[must_use]
    pub const fn extension_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            planes: PlaneAccess::EXTENSION_ONLY,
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
    /// `permissions.extension_id.source_id()` (`"ext:<id>"`).
    #[must_use]
    pub fn extension(permissions: ExtensionPermissions) -> Self {
        let source_id = permissions.extension_id.source_id();
        Self {
            source_id,
            planes: PlaneAccess {
                data: false,
                control: true,
                extension: true,
            },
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

    /// Attaches an explicit [`ExtensionPermissions`] scope to this policy, ensuring `source_id`
    /// matches `permissions.extension_id.source_id()`.
    #[must_use]
    pub fn with_extension_permissions(mut self, permissions: ExtensionPermissions) -> Self {
        self.source_id = permissions.extension_id.source_id();
        self.extension = Some(permissions);
        self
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
}
