// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative out-of-process extension manifest (`extension.toml`), validation, and `ext.*`
//! Control Plane runtime contracts shared across `host`, `gateway`, `oms`, and `om`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::hook::HookPoint;
use crate::id::{BlobId, ExtensionId};
use crate::permissions::{
    ExtensionPermissions, SyscallScope, UpcallKind, is_valid_control_call_pattern,
    is_valid_control_namespace, is_valid_signal_namespace,
};
use crate::wire::EXTENSION_PROTOCOL_VERSION;

/// Canonical manifest filename at the root of every extension bundle (`extension.toml`).
pub const EXTENSION_MANIFEST_FILE: &str = "extension.toml";

/// Current `extension.toml` schema version.
pub const EXTENSION_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Built-in host Control Plane namespace serving extension lifecycle operations (`ext.*`).
pub const EXT_CONTROL_NAMESPACE: &str = "ext";

/// Exact sensitive host environment variable names that `runtime.pass_env` may never forward.
const FORBIDDEN_PASS_ENV_EXACT: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AZURE_CLIENT_SECRET",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "KUBECONFIG",
    "DOCKER_AUTH_CONFIG",
    "NPM_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "HF_TOKEN",
];

/// Host-internal and dynamic-loader environment prefixes that `runtime.pass_env` may never forward.
///
/// Non-secret cloud configuration variables (e.g. `AWS_REGION`, `AWS_PROFILE`, `GCP_PROJECT`,
/// `OPENAI_BASE_URL`) remain forwardable when explicitly declared in `pass_env`, while actual
/// secrets are blocked via [`FORBIDDEN_PASS_ENV_EXACT`] and [`FORBIDDEN_PASS_ENV_SUFFIXES`].
const FORBIDDEN_PASS_ENV_PREFIXES: &[&str] = &["OMACHINE_", "LD_", "DYLD_"];

/// Sensitive host environment variable suffixes that `runtime.pass_env` may never forward.
const FORBIDDEN_PASS_ENV_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_SECRET",
    "_SECRET_KEY",
    "_TOKEN",
    "_PASSWORD",
    "_PASSWD",
    "_PRIVATE_KEY",
    "_CREDENTIALS",
    "_CREDENTIAL",
];

/// Returns `true` when `key` is a forbidden host environment variable that must never be
/// forwarded to an extension child process via `runtime.pass_env`.
#[must_use]
pub fn is_forbidden_pass_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    FORBIDDEN_PASS_ENV_EXACT.contains(&upper.as_str())
        || FORBIDDEN_PASS_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        || FORBIDDEN_PASS_ENV_SUFFIXES
            .iter()
            .any(|suffix| upper.ends_with(suffix))
}

/// Canonical `<os>-<arch>` target key for the currently running binary
/// (e.g. `"macos-aarch64"`, `"linux-x86_64"`, `"windows-x86_64"`).
#[must_use]
pub fn current_platform_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Validates a canonical `<os>-<arch>` key used in `[runtime.targets.<platform>]`.
#[must_use]
pub fn is_valid_platform_target(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 48 || raw.trim() != raw {
        return false;
    }
    let Some((os, arch)) = raw.split_once('-') else {
        return false;
    };
    !os.is_empty()
        && !arch.is_empty()
        && !arch.contains('-')
        && os
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && arch
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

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
    /// Unique lowercase kebab-case extension ID (`1..=30` `[a-z0-9-]`), determining `ext:<id>` isolation.
    pub id: ExtensionId,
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

/// Platform-specific binary override declared under `[runtime.targets.<os>-<arch>]`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRuntimeTarget {
    /// Relative path inside the bundle to the server-side executable for this platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Optional platform-specific positional arguments overriding `runtime.args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Relative path inside the bundle to the client-side `om-<id>` companion CLI for this platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
}

/// `[runtime]` execution section of `extension.toml`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRuntimeSection {
    /// Optional default platform-agnostic server-side executable (e.g. `"bin/oms-ext-mcp"`).
    /// May be omitted when `targets` provides platform-specific server executables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Default fixed positional arguments passed to the server-side executable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Optional default platform-agnostic client-side `om-<id>` companion CLI binary path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    /// Platform-specific binary overrides keyed by canonical `<os>-<arch>` (e.g. `"linux-x86_64"`,
    /// `"macos-aarch64"`, `"windows-x86_64"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub targets: BTreeMap<String, ExtensionRuntimeTarget>,
    /// Optional explicit non-secret host environment variable names forwarded beyond the safe OS baseline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_env: Vec<String>,
}

impl ExtensionRuntimeSection {
    /// Resolves the server-side `(command, args)` pair for `platform` (`<os>-<arch>`), preferring
    /// `targets[platform]` and falling back to top-level `command` / `args`.
    pub fn resolve_server_command(&self, platform: &str) -> Result<(&str, &[String]), String> {
        if let Some(target) = self.targets.get(platform)
            && let Some(cmd) = target.command.as_deref()
        {
            let args = target.args.as_deref().unwrap_or(self.args.as_slice());
            return Ok((cmd, args));
        }
        if let Some(cmd) = self.command.as_deref() {
            return Ok((cmd, self.args.as_slice()));
        }
        let available: Vec<&str> = self
            .targets
            .iter()
            .filter(|(_, t)| t.command.is_some())
            .map(|(k, _)| k.as_str())
            .collect();
        Err(format!(
            "no server runtime.command available for platform '{platform}' (available targets: [{}])",
            available.join(", ")
        ))
    }

    /// Resolves the client-side companion CLI relative path for `platform` (`<os>-<arch>`),
    /// preferring `targets[platform].cli_command` and falling back to top-level `cli_command`.
    #[must_use]
    pub fn resolve_cli_command(&self, platform: &str) -> Option<&str> {
        self.targets
            .get(platform)
            .and_then(|t| t.cli_command.as_deref())
            .or(self.cli_command.as_deref())
    }

    /// Enumerates every `(field_label, bundle_relative_path)` declared across top-level fields and
    /// all `[runtime.targets.<platform>]` entries for bundle packaging and validation.
    #[must_use]
    pub fn declared_bundle_paths(&self) -> Vec<(String, &str)> {
        let mut out = Vec::new();
        if let Some(cmd) = self.command.as_deref() {
            out.push(("runtime.command".to_owned(), cmd));
        }
        if let Some(cli) = self.cli_command.as_deref() {
            out.push(("runtime.cli_command".to_owned(), cli));
        }
        for (platform, target) in &self.targets {
            if let Some(cmd) = target.command.as_deref() {
                out.push((format!("runtime.targets.{platform}.command"), cmd));
            }
            if let Some(cli) = target.cli_command.as_deref() {
                out.push((format!("runtime.targets.{platform}.cli_command"), cli));
            }
        }
        out
    }
}

/// Declarative `[permissions]` section of `extension.toml` listing granted Upcalls, Syscalls,
/// hook points, and Control Plane namespaces as explicit sets (zero bool-bag drift).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionPermissionsSection {
    /// Granted Extension Plane Upcall slots (`capability`, `skill`, `hook`, `signal`, `control`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub upcalls: BTreeSet<UpcallKind>,
    /// Granted host Syscall scopes (`storage`, `timeline_submit`, `timeline_read`, `bot_control`,
    /// `prompt`, `inference`, `secrets`, `identity_sign`, `skills`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub syscalls: BTreeSet<SyscallScope>,
    /// Explicit hook points allowed when `upcalls` contains `hook`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hook_points: BTreeSet<HookPoint>,
    /// Explicit non-reserved Control Plane namespaces this extension provides when `upcalls`
    /// contains `control`. Every declared namespace must equal `extension.id` or begin with `<extension.id>-`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_provide: BTreeSet<String>,
    /// Explicit non-reserved external Control Plane RPC patterns this extension may invoke
    /// (`"*"`, `"<ns>.*"`, or `"<ns>.<action>"`). Kernel reserved namespaces are strictly forbidden.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_call: BTreeSet<String>,
    /// Explicit non-reserved custom Signal Bus namespaces this extension may emit via `"signal.emit"`.
    /// Every declared namespace must equal `extension.id` or begin with `<extension.id>-`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub signal_emit: BTreeSet<String>,
    /// Optional model allowlist for `inference.generate` when `syscalls` contains `inference`
    /// (empty = any configured model allowed, defaulting to `utility_model` when omitted).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub inference_models: BTreeSet<String>,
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
        if self.extension.version.trim().is_empty() {
            return Err("extension.version must not be empty".to_owned());
        }
        if self.extension.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "unsupported extension.protocol '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                self.extension.protocol
            ));
        }
        validate_runtime(&self.runtime)?;
        validate_permissions(&self.extension.id, &self.permissions)?;
        Ok(())
    }

    /// Converts the manifest's declarative `[permissions]` into the kernel's [`ExtensionPermissions`].
    #[must_use]
    pub fn to_permissions(&self) -> ExtensionPermissions {
        ExtensionPermissions {
            extension_id: self.extension.id.clone(),
            upcalls: self.permissions.upcalls.clone(),
            syscalls: self.permissions.syscalls.clone(),
            hook_points: self.permissions.hook_points.clone(),
            control_provide: self.permissions.control_provide.clone(),
            control_call: self.permissions.control_call.clone(),
            signal_emit: self.permissions.signal_emit.clone(),
            inference_models: self.permissions.inference_models.clone(),
        }
    }
}

fn validate_runtime(runtime: &ExtensionRuntimeSection) -> Result<(), String> {
    let mut has_server_command = false;
    if let Some(cmd) = &runtime.command {
        validate_bundle_rel_path("runtime.command", cmd)?;
        has_server_command = true;
    }
    if let Some(cli_cmd) = &runtime.cli_command {
        validate_bundle_rel_path("runtime.cli_command", cli_cmd)?;
    }
    for (platform, target) in &runtime.targets {
        if !is_valid_platform_target(platform) {
            return Err(format!(
                "invalid runtime.targets platform key '{platform}' (expected canonical '<os>-<arch>', e.g. 'linux-x86_64' or 'macos-aarch64')"
            ));
        }
        if target.command.is_none() && target.cli_command.is_none() {
            return Err(format!(
                "runtime.targets.{platform} must declare at least 'command' or 'cli_command'"
            ));
        }
        if let Some(cmd) = &target.command {
            validate_bundle_rel_path(&format!("runtime.targets.{platform}.command"), cmd)?;
            has_server_command = true;
        }
        if let Some(cli_cmd) = &target.cli_command {
            validate_bundle_rel_path(&format!("runtime.targets.{platform}.cli_command"), cli_cmd)?;
        }
    }
    if !has_server_command {
        return Err(
            "runtime must declare either 'runtime.command' or at least one 'runtime.targets.<platform>.command'"
                .to_owned(),
        );
    }
    validate_pass_env(&runtime.pass_env)?;
    Ok(())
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
        let valid_chars = !key.is_empty()
            && key.len() <= 128
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_chars {
            return Err(format!(
                "invalid runtime.pass_env variable '{key}' (must be 1..=128 ASCII [A-Za-z0-9_])"
            ));
        }
        if is_forbidden_pass_env_key(key) {
            return Err(format!(
                "forbidden runtime.pass_env variable '{key}' (host secrets, loader vars, and OMACHINE_* cannot be forwarded)"
            ));
        }
        if !seen.insert(key.as_str()) {
            return Err(format!("duplicate runtime.pass_env variable '{key}'"));
        }
    }
    Ok(())
}

fn validate_permissions(
    ext_id: &ExtensionId,
    perms: &ExtensionPermissionsSection,
) -> Result<(), String> {
    let has_hook = perms.upcalls.contains(&UpcallKind::Hook);
    if has_hook && perms.hook_points.is_empty() {
        return Err(
            "permissions.upcalls containing 'hook' requires at least one entry in hook_points"
                .to_owned(),
        );
    }
    if !has_hook && !perms.hook_points.is_empty() {
        return Err(
            "permissions.hook_points must be empty unless 'hook' is listed in upcalls".to_owned(),
        );
    }
    let has_control = perms.upcalls.contains(&UpcallKind::Control);
    if has_control && perms.control_provide.is_empty() {
        return Err(
            "permissions.upcalls containing 'control' requires at least one entry in control_provide"
                .to_owned(),
        );
    }
    if !has_control && !perms.control_provide.is_empty() {
        return Err(
            "permissions.control_provide must be empty unless 'control' is listed in upcalls"
                .to_owned(),
        );
    }
    let prefix = format!("{ext_id}-");
    for ns in &perms.control_provide {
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
    for pattern in &perms.control_call {
        if !is_valid_control_call_pattern(pattern) {
            return Err(format!(
                "invalid or reserved control call pattern '{pattern}' in permissions.control_call (expected '*', '<ns>.*', or '<ns>.<action>' on non-reserved namespaces)"
            ));
        }
    }
    for ns in &perms.signal_emit {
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
    let has_inference = perms.syscalls.contains(&SyscallScope::Inference);
    if !has_inference && !perms.inference_models.is_empty() {
        return Err(
            "permissions.inference_models must be empty unless 'inference' is listed in syscalls"
                .to_owned(),
        );
    }
    for model in &perms.inference_models {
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

/// Current static extension registry (`registry.json`) schema version.
pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

/// Returns `true` when `raw` is a valid 64-character hexadecimal SHA-256 digest (case-insensitive).
#[must_use]
pub fn is_valid_sha256_hex(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Source from which `oms` acquires an extension `.tar.gz` bundle during `"ext.install"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExtensionInstallSource {
    /// Previously uploaded content-addressed blob in `BlobStore` (local / air-gapped install).
    Blob {
        /// Content-addressed blob ID of the uploaded `.tar.gz` bundle archive.
        blob_id: BlobId,
    },
    /// Remote HTTPS `.tar.gz` bundle downloaded directly by `oms` with anti-SSRF and SHA-256 verification.
    Url {
        /// Remote bundle download URL.
        url: String,
        /// Required 64-character hex SHA-256 digest of the `.tar.gz` archive bytes.
        expected_archive_sha256: String,
    },
}

/// Request payload for Control Plane `"ext.install"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionInstallRequest {
    /// Acquisition source (`Blob` or `Url`).
    pub source: ExtensionInstallSource,
    /// Optional operator-audited SHA-256 hex digest of `extension.toml` verified against the
    /// extracted manifest before activation (defeats CLI-vs-server TOCTOU tampering).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_manifest_sha256: Option<String>,
    /// Whether to start the extension immediately after installation (defaults to `true`).
    #[serde(default = "default_true")]
    pub enable: bool,
    /// Whether replacing an already-installed extension with the same `id` is permitted.
    #[serde(default)]
    pub replace: bool,
}

/// Pure-data static extension distribution index (`registry.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRegistryIndex {
    /// Registry schema version (must equal [`REGISTRY_SCHEMA_VERSION`]).
    #[serde(default = "default_registry_schema_version")]
    pub schema_version: u32,
    /// Optional RFC 3339 generation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Published extension release entries.
    #[serde(default)]
    pub extensions: Vec<RegistryExtensionEntry>,
}

const fn default_registry_schema_version() -> u32 {
    REGISTRY_SCHEMA_VERSION
}

impl ExtensionRegistryIndex {
    /// Validates schema version, extension metadata, platform target keys, and SHA-256 digests.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != REGISTRY_SCHEMA_VERSION {
            return Err(format!(
                "unsupported registry schema_version {} (expected {REGISTRY_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let mut seen_versions = HashSet::with_capacity(self.extensions.len());
        for entry in &self.extensions {
            entry.validate()?;
            if !seen_versions.insert((entry.id.as_str(), entry.version.as_str())) {
                return Err(format!(
                    "duplicate registry entry for '{}@{}'",
                    entry.id, entry.version
                ));
            }
        }
        Ok(())
    }
}

/// Single published extension version entry inside [`ExtensionRegistryIndex`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryExtensionEntry {
    /// Canonical kebab-case extension identifier (`1..=30` `[a-z0-9-]`).
    pub id: ExtensionId,
    /// `SemVer` version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise summary shown in `om ext search`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Target Extension Plane wire protocol (must match [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol")]
    pub protocol: String,
    /// Declarative permission preview displayed to operators before confirming installation.
    #[serde(default)]
    pub permissions: ExtensionPermissionsSection,
    /// Server-side `.tar.gz` bundle artifacts keyed by canonical `<os>-<arch>` target.
    #[serde(default)]
    pub bundles: BTreeMap<String, RegistryArtifact>,
    /// Optional standalone client-side companion CLI (`om-<id>`) binary artifacts keyed by `<os>-<arch>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cli: BTreeMap<String, RegistryArtifact>,
}

impl RegistryExtensionEntry {
    /// Validates entry metadata, permissions, platform keys, and artifact SHA-256 digests.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() || self.version.trim() != self.version {
            return Err(format!(
                "registry entry '{}' has empty or untrimmed version",
                self.id
            ));
        }
        if self.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "registry entry '{}@{}' targets unsupported protocol '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                self.id, self.version, self.protocol
            ));
        }
        validate_permissions(&self.id, &self.permissions)?;
        if self.bundles.is_empty() {
            return Err(format!(
                "registry entry '{}@{}' must declare at least one platform bundle",
                self.id, self.version
            ));
        }
        for (platform, artifact) in &self.bundles {
            if !is_valid_platform_target(platform) {
                return Err(format!(
                    "registry entry '{}@{}' has invalid bundle platform '{platform}'",
                    self.id, self.version
                ));
            }
            artifact.validate(&format!("{}@{}.bundles.{platform}", self.id, self.version))?;
        }
        for (platform, artifact) in &self.cli {
            if !is_valid_platform_target(platform) {
                return Err(format!(
                    "registry entry '{}@{}' has invalid cli platform '{platform}'",
                    self.id, self.version
                ));
            }
            artifact.validate(&format!("{}@{}.cli.{platform}", self.id, self.version))?;
        }
        Ok(())
    }
}

/// Single verifiable downloadable artifact inside [`RegistryExtensionEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryArtifact {
    /// Download URL (HTTPS URL, or relative/local path when loaded from a local mirror).
    pub url: String,
    /// Lowercase 64-character hex SHA-256 digest of the downloaded artifact bytes.
    pub sha256: String,
    /// Optional declared artifact size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Optional 64-character hex SHA-256 digest of `extension.toml` inside the bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    /// Reserved optional detached cryptographic signature (e.g. Sigstore/minisign) for future releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl RegistryArtifact {
    fn validate(&self, label: &str) -> Result<(), String> {
        if self.url.trim().is_empty() || self.url.trim() != self.url {
            return Err(format!(
                "registry artifact '{label}' has empty or untrimmed url"
            ));
        }
        if self.sha256.trim() != self.sha256 || !is_valid_sha256_hex(&self.sha256) {
            return Err(format!(
                "registry artifact '{label}' has invalid sha256 '{}' (expected 64 hex chars)",
                self.sha256
            ));
        }
        if let Some(m) = &self.manifest_sha256
            && (m.trim() != m || !is_valid_sha256_hex(m))
        {
            return Err(format!(
                "registry artifact '{label}' has invalid manifest_sha256 '{m}' (expected 64 hex chars)"
            ));
        }
        Ok(())
    }
}

const fn default_true() -> bool {
    true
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
    /// Canonical kebab-case extension identifier (`1..=30` `[a-z0-9-]`).
    pub id: ExtensionId,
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
    pub id: ExtensionId,
    /// `true` when an installed extension existed and was removed.
    pub removed: bool,
    /// Number of `StateStore` keys purged under `ext:<id>:*`.
    pub wiped_state_keys: usize,
    /// Number of `StaticSlot` entries purged under `ext:<id>:*`.
    pub wiped_slots: usize,
    /// Number of host `SecretStore` entries purged from namespace `<id>`.
    pub wiped_secrets: usize,
}
