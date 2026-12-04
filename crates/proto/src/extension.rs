// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative out-of-process extension manifest (`extension.toml`), validation, and `ext.*`
//! Control Plane runtime contracts shared across `host`, `gateway`, `oms`, and `om`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::hook::HookPoint;
use crate::identity::{ExtensionPermissions, SyscallAccess, UpcallAccess, is_valid_extension_id};
use crate::wire::EXTENSION_PROTOCOL_VERSION;

/// Canonical manifest filename at the root of every extension bundle (`extension.toml`).
pub const EXTENSION_MANIFEST_FILE: &str = "extension.toml";

/// Current `extension.toml` schema version.
pub const EXTENSION_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Built-in host Control Plane namespace serving extension lifecycle operations (`ext.*`).
pub const EXT_CONTROL_NAMESPACE: &str = "ext";

/// Maximum length of a Control Plane namespace declared in `extension.toml`.
const MAX_DECLARED_NAMESPACE_LEN: usize = 30;

/// Reserved kernel and host Control Plane namespaces that extensions may never claim.
const RESERVED_DECLARED_NAMESPACES: &[&str] = &[
    "status",
    "config",
    "slot",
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

/// Declarative manifest parsed from `extension.toml` describing an out-of-process extension's
/// identity, executable entrypoints, and strict least-privilege Upcall/Syscall boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionManifest {
    /// Manifest schema version (must equal [`EXTENSION_MANIFEST_SCHEMA_VERSION`]).
    #[serde(default = "default_manifest_schema_version")]
    pub schema_version: u32,
    /// Human-readable extension identity and protocol version.
    pub extension: ExtensionMetaSection,
    /// Server-side runtime executable and optional client-side CLI helper.
    pub runtime: ExtensionRuntimeSection,
    /// Least-privilege Upcall and Syscall permissions enforced by `oms` and `kernel`.
    #[serde(default)]
    pub permissions: ExtensionPermissionsSection,
}

const fn default_manifest_schema_version() -> u32 {
    EXTENSION_MANIFEST_SCHEMA_VERSION
}

/// `[extension]` metadata section of `extension.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionMetaSection {
    /// Unique lowercase extension ID (`1..=30` `[a-z0-9_-]`), determining `ext:<id>` isolation.
    pub id: String,
    /// `SemVer` version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise summary shown in `om ext list` / `om ext inspect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Target Extension Plane wire protocol (must match [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol")]
    pub protocol: String,
}

fn default_extension_protocol() -> String {
    EXTENSION_PROTOCOL_VERSION.to_owned()
}

/// `[runtime]` execution section of `extension.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRuntimeSection {
    /// Relative path inside the installed extension bundle to the server-side executable (e.g. `"bin/oms-ext-mcp"`).
    pub command: String,
    /// Optional fixed positional arguments passed to `command`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Optional relative path inside the bundle to a client-side `om-<id>` companion CLI binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    /// Optional explicit host environment variable names forwarded beyond the safe OS baseline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_env: Vec<String>,
}

/// `[permissions]` section of `extension.toml`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionPermissionsSection {
    /// Allowed Extension Plane Upcalls, hook points, and Control Plane namespaces.
    #[serde(default)]
    pub upcalls: ExtensionUpcallsSection,
    /// Allowed Control Plane host Syscall families.
    #[serde(default)]
    pub syscalls: SyscallAccess,
}

/// `[permissions.upcalls]` section combining Upcall flags with fine-grained whitelists.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionUpcallsSection {
    /// Permit registering `CapabilityGroup` tools.
    #[serde(default)]
    pub capability: bool,
    /// Permit registering synchronous hooks on `hook_points`.
    #[serde(default)]
    pub hook: bool,
    /// Permit subscribing to asynchronous read-only `ObserveEvent` streams.
    #[serde(default)]
    pub observe: bool,
    /// Permit registering Control Plane handlers under `control_namespaces`.
    #[serde(default)]
    pub control: bool,
    /// Explicit hook points allowed when `hook == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hook_points: Vec<HookPoint>,
    /// Explicit non-reserved Control Plane namespaces allowed when `control == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_namespaces: Vec<String>,
}

impl ExtensionManifest {
    /// Validates manifest schema version, identifiers, relative entrypoint paths, and permissions.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EXTENSION_MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "unsupported extension.toml schema_version {} (expected {EXTENSION_MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if !is_valid_extension_id(&self.extension.id) {
            return Err(format!(
                "invalid extension.id '{}' (expected 1..=30 lowercase ASCII [a-z0-9_-])",
                self.extension.id
            ));
        }
        if self.extension.version.trim().is_empty() {
            return Err("extension.version must not be empty".to_owned());
        }
        if self.extension.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "unsupported extension.protocol '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                self.extension.protocol
            ));
        }
        validate_bundle_rel_path("runtime.command", &self.runtime.command)?;
        if let Some(cli_cmd) = &self.runtime.cli_command {
            validate_bundle_rel_path("runtime.cli_command", cli_cmd)?;
        }
        validate_pass_env(&self.runtime.pass_env)?;
        validate_upcalls(&self.permissions.upcalls)?;
        Ok(())
    }

    /// Converts the manifest's declarative `[permissions]` into the kernel's [`ExtensionPermissions`].
    #[must_use]
    pub fn to_permissions(&self) -> ExtensionPermissions {
        let up = &self.permissions.upcalls;
        ExtensionPermissions {
            extension_id: self.extension.id.clone(),
            upcalls: UpcallAccess {
                capability: up.capability,
                hook: up.hook,
                observe: up.observe,
                control: up.control,
            },
            syscalls: self.permissions.syscalls,
            hook_points: up.hook_points.clone(),
            control_namespaces: up.control_namespaces.clone(),
        }
    }
}

fn validate_bundle_rel_path(field: &str, raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(format!("{field} must be a non-empty trimmed relative path"));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains(':') {
        return Err(format!(
            "{field} '{raw}' must be a bundle-relative path (absolute paths forbidden)"
        ));
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "{field} '{raw}' contains forbidden path segment '{segment}'"
            ));
        }
    }
    Ok(())
}

fn validate_pass_env(vars: &[String]) -> Result<(), String> {
    let mut seen = HashSet::with_capacity(vars.len());
    for key in vars {
        let valid = !key.is_empty()
            && key.len() <= 128
            && !key.starts_with("OMACHINE_")
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid {
            return Err(format!(
                "invalid runtime.pass_env variable '{key}' (must be [A-Za-z0-9_] and never OMACHINE_*)"
            ));
        }
        if !seen.insert(key.as_str()) {
            return Err(format!("duplicate runtime.pass_env variable '{key}'"));
        }
    }
    Ok(())
}

fn validate_upcalls(up: &ExtensionUpcallsSection) -> Result<(), String> {
    if up.hook && up.hook_points.is_empty() {
        return Err(
            "permissions.upcalls.hook = true requires at least one entry in hook_points".to_owned(),
        );
    }
    if !up.hook && !up.hook_points.is_empty() {
        return Err("permissions.upcalls.hook_points must be empty when hook = false".to_owned());
    }
    if up.control && up.control_namespaces.is_empty() {
        return Err(
            "permissions.upcalls.control = true requires at least one entry in control_namespaces"
                .to_owned(),
        );
    }
    if !up.control && !up.control_namespaces.is_empty() {
        return Err(
            "permissions.upcalls.control_namespaces must be empty when control = false".to_owned(),
        );
    }
    let mut seen_ns = HashSet::with_capacity(up.control_namespaces.len());
    for ns in &up.control_namespaces {
        let valid = !ns.is_empty()
            && ns.len() <= MAX_DECLARED_NAMESPACE_LEN
            && ns
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            && !RESERVED_DECLARED_NAMESPACES.contains(&ns.as_str());
        if !valid {
            return Err(format!(
                "invalid or reserved control namespace '{ns}' in permissions.upcalls.control_namespaces"
            ));
        }
        if !seen_ns.insert(ns.as_str()) {
            return Err(format!(
                "duplicate control namespace '{ns}' in permissions.upcalls.control_namespaces"
            ));
        }
    }
    Ok(())
}

/// Live lifecycle status of an installed host-supervised extension.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionRuntimeState {
    /// Spawned and connecting to `WS /v1/extension`.
    Starting,
    /// Running and connected to `ExtensionPlane`.
    Running,
    /// Process exited unexpectedly and is backing off before restart.
    Degraded,
    /// Cleanly stopped (e.g. during reload or shutdown).
    #[default]
    Stopped,
    /// Explicitly disabled by the operator (process not spawned).
    Disabled,
    /// Repeated crash threshold tripped; requires operator `ext.reload`.
    Failed,
}

impl ExtensionRuntimeState {
    /// Lowercase status label for CLI tables and diagnostics.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Degraded => "degraded",
            Self::Stopped => "stopped",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
        }
    }
}

/// Concise operational summary returned by Control Plane `"ext.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    /// Canonical extension identifier (`1..=30` `[a-z0-9_-]`).
    pub id: String,
    /// Manifest `SemVer` version string.
    pub version: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether this extension is enabled to run.
    pub enabled: bool,
    /// Current supervisor lifecycle state.
    pub state: ExtensionRuntimeState,
    /// `true` when the extension currently holds an active `WS /v1/extension` session.
    pub connected: bool,
    /// Active OS process ID when running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Active monotonic `ExtensionSession` epoch when connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// Cumulative crash restarts observed since host boot.
    pub restarts: u64,
    /// Effective least-privilege permission boundary granted to this extension.
    pub permissions: ExtensionPermissions,
    /// Most recent supervisor or launch failure message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Detailed diagnostic view returned by Control Plane `"ext.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDetail {
    /// Concise live summary.
    pub summary: ExtensionSummary,
    /// Full validated `extension.toml` manifest.
    pub manifest: ExtensionManifest,
    /// Installation timestamp in Unix epoch milliseconds.
    pub installed_at_ms: i64,
    /// Recent bounded `stderr` lines captured from the supervised process.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
}

/// Outcome returned by Control Plane `"ext.install"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionInstallResult {
    /// Installed extension summary after initial start/reconciliation.
    pub extension: ExtensionSummary,
    /// `true` when replacing an already-installed extension with the same `id`.
    pub replaced: bool,
}

/// Outcome returned by Control Plane `"ext.remove"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRemoveResult {
    /// Target extension identifier.
    pub id: String,
    /// `true` when an installed extension existed and was removed.
    pub removed: bool,
    /// Number of `StateStore` keys purged under `ext:<id>:*`.
    pub wiped_state_keys: usize,
    /// Number of `StaticSlot` entries purged under `ext:<id>:*`.
    pub wiped_slots: usize,
    /// Number of host `SecretStore` entries purged from namespace `<id>`.
    pub wiped_secrets: usize,
}
