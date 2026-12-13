// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative out-of-process extension manifest (`extension.toml` v2), managed configuration
//! schema, versioned `[contracts]`, static dependency graph, Ed25519 trust ring, reproducible
//! lockfile, and `ext.*` Control Plane runtime contracts shared across `host`, `gateway`, `oms`,
//! `sdk`, and `om`.

pub mod config;
pub mod graph;
pub mod lockfile;
pub mod trust;

pub use config::{
    ConfigApplyAction, ConfigCondition, ConfigEvaluation, ConfigFieldSpec, ConfigFieldType,
    ConfigReloadMode, ConfigSuggestionSource, DEFAULT_EXTENSION_CONFIG_SCHEMA_VERSION,
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSchema,
    ExtensionConfigSnapshot, ExtensionConfigTestRequest, ExtensionConfigTestResult,
    ExtensionConfigView, MAX_EXT_CONFIG_COND_IN, MAX_EXT_CONFIG_FIELDS, MAX_EXT_CONFIG_KEY_LEN,
    MAX_EXT_CONFIG_LIST_ITEM_BYTES, MAX_EXT_CONFIG_LIST_ITEMS, MAX_EXT_CONFIG_META_BYTES,
    MAX_EXT_CONFIG_OPTIONS, MAX_EXT_CONFIG_SECRET_BYTES, MAX_EXT_CONFIG_STRING_BYTES,
    MAX_EXT_CONFIG_SUGGESTIONS, SecretFieldStatus, ValidatedConfigPatch, is_valid_config_field_key,
};
pub use graph::{
    ExtensionDependencyEdge, ExtensionDependencyGraph, ExtensionDependencyGraphView,
    ExtensionDependencyNode,
};
pub use lockfile::{
    EXTENSION_LOCKFILE_NAME, EXTENSION_LOCKFILE_SCHEMA_VERSION, ExtensionLockfile,
    LockedExtensionEntry,
};
pub use trust::{
    BUNDLE_SIGNATURE_FILE, BUNDLE_SIGNATURE_SCHEMA_VERSION, BundleSignature, BundleSignatureClaim,
    EXTENSION_TRUST_STORE_SCHEMA_VERSION, ExtensionTrustAddRequest, ExtensionTrustPolicy,
    ExtensionTrustStore, MAX_TRUST_KEY_ID_LEN, OFFICIAL_RELEASE_KEY_ID,
    OFFICIAL_RELEASE_PUBLIC_KEY, RegistryEnvelopeClaim, TrustedKeyRecord, TrustedKeyRole,
    bundle_signing_payload, canonical_json_bytes, cli_signing_payload,
    decode_ed25519_public_key_b64, decode_ed25519_signature_b64, is_valid_trust_key_id,
    registry_signing_payload,
};
#[cfg(feature = "verify")]
pub use trust::{
    ed25519_public_key_b64, sign_ed25519_payload, verify_ed25519_signature,
    verify_trusted_bundle_signature, verify_trusted_cli_signature,
    verify_trusted_registry_envelope,
};

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::contract::{ContractId, ExtensionFeature, InterfaceContract, SemVer, SignalContract};
use crate::hook::HookPoint;
use crate::id::{BlobId, ExtensionId, PackageId};
use crate::permissions::{
    ExtensionPermissions, SELF_NAMESPACE_TOKEN, SyscallScope, UpcallKind,
    is_valid_self_namespace_template, resolve_self_namespace_template,
};
use crate::wire::{
    EXTENSION_API_LEVEL, EXTENSION_PROTOCOL_VERSION, is_supported_extension_api_level,
};

/// Canonical manifest filename at the root of every extension bundle (`extension.toml`).
pub const EXTENSION_MANIFEST_FILE: &str = "extension.toml";

/// Current `extension.toml` schema version (`2` — two-layer `PackageId`, `api_level`, `[contracts]`,
/// and `$self`-only self-owned namespace templates).
pub const EXTENSION_MANIFEST_SCHEMA_VERSION: u32 = 2;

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

/// Declarative manifest parsed from `extension.toml` (`schema_version = 2`) describing an
/// out-of-process extension's global package identity, ABI compatibility, versioned contracts,
/// executable entrypoints, and `$self`-bound least-privilege boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionManifest {
    /// Manifest schema version (must equal [`EXTENSION_MANIFEST_SCHEMA_VERSION`]).
    #[serde(default = "default_manifest_schema_version")]
    pub schema_version: u32,
    /// Global package identity, `SemVer`, protocol line, and `api_level`.
    pub extension: ExtensionMetaSection,
    /// Declarative versioned inter-extension interface and signal contracts (`[contracts]`).
    #[serde(default, skip_serializing_if = "ExtensionContractsSection::is_empty")]
    pub contracts: ExtensionContractsSection,
    /// Server-side runtime executable and optional client-side CLI helper.
    pub runtime: ExtensionRuntimeSection,
    /// Least-privilege Upcall and Syscall permissions enforced by `oms` and `kernel`.
    #[serde(default)]
    pub permissions: ExtensionPermissionsSection,
    /// Optional declarative host-managed configuration schema (`[config]` / `[[config.fields]]`).
    #[serde(default, skip_serializing_if = "ExtensionConfigSchema::is_empty")]
    pub config: ExtensionConfigSchema,
}

const fn default_manifest_schema_version() -> u32 {
    EXTENSION_MANIFEST_SCHEMA_VERSION
}

/// `[extension]` metadata section of `extension.toml` (`schema_version = 2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionMetaSection {
    /// Global publisher-scoped package identifier (`"<publisher>/<name>"`, e.g. `"omachine/realtime"`).
    pub package: PackageId,
    /// Strict `SemVer 2.0.0` version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise summary shown in `om ext list` / `om ext inspect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Target Extension Plane wire protocol line (must match [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol")]
    pub protocol: String,
    /// Monotonic Extension Plane `api_level` targeted by this extension (defaults to [`EXTENSION_API_LEVEL`]).
    #[serde(default = "default_extension_api_level")]
    pub api_level: u32,
    /// Optional host Extension Plane features strictly required for this extension to function.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub required_features: BTreeSet<String>,
}

fn default_extension_protocol() -> String {
    EXTENSION_PROTOCOL_VERSION.to_owned()
}

const fn default_extension_api_level() -> u32 {
    EXTENSION_API_LEVEL
}

/// `[contracts]` section of `extension.toml` declaring versioned interface and signal contracts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionContractsSection {
    /// Versioned Control interface and Signal schema contracts provided by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub provides: BTreeSet<ContractId>,
    /// Hard versioned contracts required before boot and protected against unsafe removal.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub requires: BTreeSet<ContractId>,
    /// Soft optional versioned contracts (never block boot or removal).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional: BTreeSet<ContractId>,
    /// Optional CLI auto-install provider package hints keyed by contract (never enforced at runtime).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub recommended_providers: BTreeMap<ContractId, PackageId>,
}

impl ExtensionContractsSection {
    /// Returns `true` when all contract sets and provider hints are empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.provides.is_empty()
            && self.requires.is_empty()
            && self.optional.is_empty()
            && self.recommended_providers.is_empty()
    }

    /// Validates that `provides`, `requires`, `optional`, and `recommended_providers` are
    /// internally consistent (no self-required provided contracts, no overlap between `requires`
    /// and `optional`, and every provider hint references a declared `requires` or `optional` entry).
    pub fn validate(&self) -> Result<(), String> {
        for req in &self.requires {
            if self.provides.iter().any(|p| p.satisfies(req)) {
                return Err(format!(
                    "contracts.requires '{req}' cannot be satisfied by this extension's own contracts.provides"
                ));
            }
            if self.optional.contains(req) {
                return Err(format!(
                    "contract '{req}' cannot appear in both contracts.requires and contracts.optional"
                ));
            }
        }
        for contract in self.recommended_providers.keys() {
            if !self.requires.contains(contract) && !self.optional.contains(contract) {
                return Err(format!(
                    "contracts.recommended_providers entry '{contract}' must appear in contracts.requires or contracts.optional"
                ));
            }
        }
        Ok(())
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Default fixed positional arguments passed to the server-side executable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Optional default platform-agnostic client-side `om-<id>` companion CLI binary path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_command: Option<String>,
    /// Platform-specific binary overrides keyed by canonical `<os>-<arch>`.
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
/// hook points, `$self`-bound namespaces, and cross-extension Control Plane grants.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionPermissionsSection {
    /// Granted Extension Plane Upcall slots (`capability`, `skill`, `hook`, `signal`, `control`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub upcalls: BTreeSet<UpcallKind>,
    /// Granted host Syscall scopes.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub syscalls: BTreeSet<SyscallScope>,
    /// Explicit hook points allowed when `upcalls` contains `hook`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hook_points: BTreeSet<HookPoint>,
    /// Self-owned Control Plane namespace templates (`"$self"` or `"$self-<suffix>"` inside
    /// `extension.toml`; concrete `<id>` also accepted in inline `[[extensions.external]]`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_provide: BTreeSet<String>,
    /// Explicit non-reserved external Control Plane RPC patterns (`"*"`, `"<ns>.*"`, `"<ns>.<action>"`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_call: BTreeSet<String>,
    /// Explicit non-reserved external Control Plane interface grants (`"<iface>@<major>"` or
    /// `"<iface>@<major>.<action>"`) decoupled from concrete instance names.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub control_call_interfaces: BTreeSet<String>,
    /// Self-owned custom Signal Bus namespace templates (`"$self"` or `"$self-<suffix>"` inside
    /// `extension.toml`; concrete `<id>` also accepted in inline `[[extensions.external]]`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub signal_emit: BTreeSet<String>,
    /// Optional model allowlist for `inference.generate` when `syscalls` contains `inference`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub inference_models: BTreeSet<String>,
}

impl ExtensionPermissionsSection {
    /// Validates that `control_provide` and `signal_emit` strictly use `"$self"` / `"$self-<suffix>"`
    /// templates (enforced on all `extension.toml` manifests and `registry.json` entries so every
    /// packaged extension is `--as` multi-instance safe by construction).
    pub fn validate_manifest_templates(&self) -> Result<(), String> {
        for ns in &self.control_provide {
            if !is_valid_self_namespace_template(ns) {
                return Err(format!(
                    "permissions.control_provide entry '{ns}' in extension.toml must use '$self' or '$self-<suffix>' (hardcoded instance IDs are forbidden)"
                ));
            }
        }
        for ns in &self.signal_emit {
            if !is_valid_self_namespace_template(ns) {
                return Err(format!(
                    "permissions.signal_emit entry '{ns}' in extension.toml must use '$self' or '$self-<suffix>' (hardcoded instance IDs are forbidden)"
                ));
            }
        }
        Ok(())
    }

    /// Projects this declarative `[permissions]` section into validated concrete
    /// [`ExtensionPermissions`] bound to a specific mounted `extension_id`, expanding any `"$self"`
    /// / `"$self-<suffix>"` templates cleanly.
    pub fn bind_permissions(
        &self,
        extension_id: &ExtensionId,
    ) -> Result<ExtensionPermissions, String> {
        let mut control_provide = BTreeSet::new();
        for ns in &self.control_provide {
            let resolved = if ns == SELF_NAMESPACE_TOKEN || ns.starts_with("$self-") {
                resolve_self_namespace_template(ns, extension_id)?
            } else {
                ns.clone()
            };
            control_provide.insert(resolved);
        }
        let mut signal_emit = BTreeSet::new();
        for ns in &self.signal_emit {
            let resolved = if ns == SELF_NAMESPACE_TOKEN || ns.starts_with("$self-") {
                resolve_self_namespace_template(ns, extension_id)?
            } else {
                ns.clone()
            };
            signal_emit.insert(resolved);
        }
        let perms = ExtensionPermissions {
            extension_id: extension_id.clone(),
            upcalls: self.upcalls.clone(),
            syscalls: self.syscalls.clone(),
            hook_points: self.hook_points.clone(),
            control_provide,
            control_call: self.control_call.clone(),
            control_call_interfaces: self.control_call_interfaces.clone(),
            signal_emit,
            inference_models: self.inference_models.clone(),
        };
        perms.validate()?;
        Ok(perms)
    }
}

/// Maximum UTF-8 byte length for short extension metadata fields (`name`, `version`, `platform`).
pub const MAX_EXTENSION_METADATA_BYTES: usize = 64;

/// Maximum UTF-8 byte length for an extension `description` field.
pub const MAX_EXTENSION_DESCRIPTION_BYTES: usize = 512;

/// Validates and normalizes an optional extension metadata string (`trim`, empty -> `None`,
/// rejecting control characters and values exceeding `max_bytes`).
pub fn normalize_extension_metadata_field(
    field: &str,
    raw: Option<&str>,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max_bytes {
        return Err(format!(
            "extension metadata '{field}' exceeds maximum of {max_bytes} bytes"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "extension metadata '{field}' must not contain control characters"
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

impl ExtensionManifest {
    /// Validates manifest schema version, `PackageId`, `SemVer`, ABI compatibility syntax,
    /// `[contracts]`, relative entrypoint paths, `$self`-only self-owned permissions, and `[config]`.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EXTENSION_MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "unsupported extension.toml schema_version {} (expected {EXTENSION_MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        SemVer::parse(&self.extension.version)?;
        if self.extension.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "unsupported extension.protocol '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                self.extension.protocol
            ));
        }
        if self.extension.api_level == 0 {
            return Err("extension.api_level must be >= 1".to_owned());
        }
        let _ = normalize_extension_metadata_field(
            "name",
            self.extension.name.as_deref(),
            MAX_EXTENSION_METADATA_BYTES,
        )?;
        let _ = normalize_extension_metadata_field(
            "description",
            self.extension.description.as_deref(),
            MAX_EXTENSION_DESCRIPTION_BYTES,
        )?;
        for feature in &self.extension.required_features {
            if !ExtensionFeature::is_valid_wire_name(feature) {
                return Err(format!(
                    "invalid extension.required_features entry '{feature}' (expected lowercase snake_case [a-z0-9_])"
                ));
            }
        }
        self.contracts.validate()?;
        validate_runtime(&self.runtime)?;
        self.permissions.validate_manifest_templates()?;
        // Validate bound permissions against a synthetic canonical mount ID (`package.name()`).
        let probe_id = ExtensionId::new(self.extension.package.name())
            .map_err(|err| format!("invalid package name: {err}"))?;
        let _ = self.permissions.bind_permissions(&probe_id)?;
        self.config
            .validate(&self.permissions.control_provide, &self.permissions.upcalls)?;
        Ok(())
    }

    /// Verifies that this manifest's `protocol`, `api_level`, and `required_features` are
    /// supported by the currently running O-Machine host/kernel generation.
    pub fn validate_host_compatibility(&self) -> Result<(), String> {
        if self.extension.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "extension '{}' requires protocol '{}' (host supports '{EXTENSION_PROTOCOL_VERSION}')",
                self.extension.package, self.extension.protocol
            ));
        }
        if !is_supported_extension_api_level(self.extension.api_level) {
            return Err(format!(
                "extension '{}' targets api_level {} outside host supported window [{}..={}]",
                self.extension.package,
                self.extension.api_level,
                crate::wire::MIN_SUPPORTED_EXTENSION_API_LEVEL,
                EXTENSION_API_LEVEL
            ));
        }
        let supported = ExtensionFeature::supported_wire_names();
        let missing: Vec<&str> = self
            .extension
            .required_features
            .iter()
            .filter(|f| !supported.contains(f.as_str()))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "extension '{}' requires unsupported host features [{}]",
                self.extension.package,
                missing.join(", ")
            ));
        }
        Ok(())
    }

    /// Derives the default local mount [`ExtensionId`] from `extension.package`.
    pub fn default_extension_id(&self) -> Result<ExtensionId, String> {
        self.extension.package.default_extension_id()
    }

    /// Binds this manifest's `$self` permission templates to a concrete mounted `instance_id`.
    pub fn bind_permissions(
        &self,
        instance_id: &ExtensionId,
    ) -> Result<ExtensionPermissions, String> {
        self.permissions.bind_permissions(instance_id)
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

/// Current static extension registry (`registry.json`) schema version (`2` — signed envelope with
/// monotonic `sequence`, `expires_at_ms`, `PackageId`, `api_level`, and `[contracts]`).
pub const REGISTRY_SCHEMA_VERSION: u32 = 2;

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
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionInstallRequest {
    /// Acquisition source (`Blob` or `Url`).
    pub source: ExtensionInstallSource,
    /// Optional explicit local mount [`ExtensionId`] overriding `package.default_extension_id()`
    /// (CLI `--as <id>`, enabling multi-instance & multi-major coexistence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ExtensionId>,
    /// Optional operator-audited SHA-256 hex digest of `extension.toml` verified against the
    /// extracted manifest before activation (defeats CLI-vs-server TOCTOU tampering; required
    /// alongside `approve_permissions: true` when an upgrade escalates privileges).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_manifest_sha256: Option<String>,
    /// Explicit operator confirmation of privilege escalations computed by `PermissionDiff` on
    /// hot upgrade (requires matching `expected_manifest_sha256`).
    #[serde(default)]
    pub approve_permissions: bool,
    /// Explicitly permit installing an unsigned local `Blob` bundle under `TrustPolicy::Strict`
    /// (always rejected under `TrustPolicy::Enforced` and for remote `Url` sources).
    #[serde(default)]
    pub allow_unsigned: bool,
    /// Explicitly permit replacing an installed extension with a lower `SemVer` version.
    #[serde(default)]
    pub allow_downgrade: bool,
    /// Explicitly permit installing even when one or more `[contracts].requires` providers are
    /// not yet installed/connected (extension boots into `NeedsDependencies` until satisfied).
    #[serde(default)]
    pub allow_missing_deps: bool,
    /// Explicitly permit replacing an existing instance `<id>` with a bundle declaring a different
    /// global `PackageId` (defeats publisher hijack on `--replace`).
    #[serde(default)]
    pub replace_package: bool,
    /// Skip pre-upgrade `data/` directory snapshot when non-CoW disk size exceeds `max_snapshot_mb`.
    #[serde(default)]
    pub skip_data_snapshot: bool,
    /// Override reverse-dependency breaking-contract checks during an upgrade.
    #[serde(default)]
    pub force: bool,
    /// Optional trusted Ed25519 signing key identifier verifying the bundle archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// Optional Base64URL-no-pad Ed25519 signature over the canonical bundle signing payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Whether to start the extension immediately after installation (defaults to `true`).
    #[serde(default = "default_true")]
    pub enable: bool,
    /// Whether replacing an already-installed extension at the same mount `id` is permitted.
    #[serde(default)]
    pub replace: bool,
}

/// Signed static extension distribution index (`registry.json`, `schema_version = 2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRegistryIndex {
    /// Registry schema version (must equal [`REGISTRY_SCHEMA_VERSION`]).
    #[serde(default = "default_registry_schema_version")]
    pub schema_version: u32,
    /// Strictly monotonic publication sequence number defeating index rollback attacks.
    #[serde(default)]
    pub sequence: u64,
    /// Index expiration timestamp in Unix epoch milliseconds (`0` = non-expiring; defeats freeze attacks).
    #[serde(default)]
    pub expires_at_ms: i64,
    /// Optional RFC 3339 generation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Optional trusted `TrustedKeyRole::Registry` key identifier that signed this index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// Optional Base64URL-no-pad Ed25519 signature over `registry_signing_payload(unsigned_index)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Published extension release entries.
    #[serde(default)]
    pub extensions: Vec<RegistryExtensionEntry>,
}

const fn default_registry_schema_version() -> u32 {
    REGISTRY_SCHEMA_VERSION
}

impl ExtensionRegistryIndex {
    /// Validates schema version, extension metadata, contracts, platform target keys, and digests.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != REGISTRY_SCHEMA_VERSION {
            return Err(format!(
                "unsupported registry schema_version {} (expected {REGISTRY_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if let Some(key_id) = &self.key_id
            && !is_valid_trust_key_id(key_id)
        {
            return Err(format!("invalid registry key_id '{key_id}'"));
        }
        if let Some(sig) = &self.signature {
            decode_ed25519_signature_b64(sig)?;
        }
        let mut seen_versions = HashSet::with_capacity(self.extensions.len());
        for entry in &self.extensions {
            entry.validate()?;
            if !seen_versions.insert((entry.package.as_str(), entry.version.as_str())) {
                return Err(format!(
                    "duplicate registry entry for '{}@{}'",
                    entry.package, entry.version
                ));
            }
        }
        Ok(())
    }

    /// Serializes this index with its `"signature"` field omitted for canonical Ed25519 signing
    /// and verification.
    pub fn unsigned_json_value(&self) -> Result<Value, String> {
        let mut copy = self.clone();
        copy.signature = None;
        serde_json::to_value(&copy)
            .map_err(|err| format!("failed to serialize unsigned registry index: {err}"))
    }
}

/// Single published extension version entry inside [`ExtensionRegistryIndex`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryExtensionEntry {
    /// Global publisher-scoped package identifier (`"<publisher>/<name>"`).
    pub package: PackageId,
    /// Strict `SemVer 2.0.0` version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise summary shown in `om ext search`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Target Extension Plane wire protocol line (must match [`EXTENSION_PROTOCOL_VERSION`]).
    #[serde(default = "default_extension_protocol")]
    pub protocol: String,
    /// Monotonic Extension Plane `api_level` targeted by this package.
    #[serde(default = "default_extension_api_level")]
    pub api_level: u32,
    /// Optional host Extension Plane features strictly required by this package.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub required_features: BTreeSet<String>,
    /// Declared inter-extension versioned contracts (`provides`, `requires`, `optional`).
    #[serde(default, skip_serializing_if = "ExtensionContractsSection::is_empty")]
    pub contracts: ExtensionContractsSection,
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
    /// Validates entry metadata, `SemVer`, contracts, permissions, platform keys, and digests.
    pub fn validate(&self) -> Result<(), String> {
        SemVer::parse(&self.version)?;
        if self.protocol != EXTENSION_PROTOCOL_VERSION {
            return Err(format!(
                "registry entry '{}@{}' targets unsupported protocol '{}' (expected '{EXTENSION_PROTOCOL_VERSION}')",
                self.package, self.version, self.protocol
            ));
        }
        if self.api_level == 0 {
            return Err(format!(
                "registry entry '{}@{}' must have api_level >= 1",
                self.package, self.version
            ));
        }
        for feature in &self.required_features {
            if !ExtensionFeature::is_valid_wire_name(feature) {
                return Err(format!(
                    "registry entry '{}@{}' has invalid required_feature '{feature}'",
                    self.package, self.version
                ));
            }
        }
        self.contracts.validate()?;
        self.permissions.validate_manifest_templates()?;
        let probe_id = ExtensionId::new(self.package.name())
            .map_err(|err| format!("invalid package name: {err}"))?;
        let _ = self.permissions.bind_permissions(&probe_id)?;
        if self.bundles.is_empty() {
            return Err(format!(
                "registry entry '{}@{}' must declare at least one platform bundle",
                self.package, self.version
            ));
        }
        for (platform, artifact) in &self.bundles {
            if !is_valid_platform_target(platform) {
                return Err(format!(
                    "registry entry '{}@{}' has invalid bundle platform '{platform}'",
                    self.package, self.version
                ));
            }
            artifact.validate(&format!(
                "{}@{}.bundles.{platform}",
                self.package, self.version
            ))?;
        }
        for (platform, artifact) in &self.cli {
            if !is_valid_platform_target(platform) {
                return Err(format!(
                    "registry entry '{}@{}' has invalid cli platform '{platform}'",
                    self.package, self.version
                ));
            }
            artifact.validate(&format!("{}@{}.cli.{platform}", self.package, self.version))?;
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
    /// Optional trusted Ed25519 publisher key identifier that produced `signature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// Optional detached Base64URL-no-pad Ed25519 signature.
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
        if let Some(key_id) = &self.key_id
            && !is_valid_trust_key_id(key_id)
        {
            return Err(format!(
                "registry artifact '{label}' has invalid key_id '{key_id}'"
            ));
        }
        if let Some(sig) = &self.signature {
            decode_ed25519_signature_b64(sig)
                .map_err(|err| format!("registry artifact '{label}': {err}"))?;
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
    /// Enabled and installed cleanly, awaiting required `[config]` fields before process launch.
    NeedsConfig,
    /// Enabled and configured cleanly, awaiting required `[contracts].requires` providers before boot.
    NeedsDependencies,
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
            Self::NeedsConfig => "needs_config",
            Self::NeedsDependencies => "needs_dependencies",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Degraded => "degraded",
            Self::Stopped => "stopped",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
        }
    }
}

/// Explicit management posture distinguishing locally supervised extensions from externally
/// hosted sidecars or remote paired nodes (zero fake default fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtensionManagement {
    /// Installed and supervised locally by a host `ExtensionSupervisor` (`oms`).
    Supervised {
        /// Whether this extension is enabled to run.
        enabled: bool,
        /// Current supervisor lifecycle state.
        state: ExtensionRuntimeState,
        /// Active OS process ID when running.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
        /// Cumulative crash restarts observed since host boot.
        #[serde(default)]
        restarts: u64,
        /// Monotonic revision of the host-managed declarative config (`0` when unconfigured).
        #[serde(default)]
        config_revision: u64,
        /// Currently visible required `[config]` field keys missing a value or secret.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missing_config: Vec<String>,
        /// Hard `[contracts].requires` entries awaiting a running provider before startup.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missing_dependencies: Vec<ContractId>,
        /// `true` when a committed `.last-good/` 4-in-1 snapshot is available for `ext.rollback`.
        #[serde(default)]
        rollback_available: bool,
        /// Most recent supervisor or launch failure message, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
    /// Externally hosted sidecar (`[[extensions.external]]`) or remote paired node authenticated
    /// via `TokenStore` (`TokenPolicy::extension(...)`).
    External {
        /// `true` when backed by at least one persisted bearer token (`token.create` / `pair.create`);
        /// `false` for static in-memory sidecar token files.
        persisted: bool,
        /// Active bearer token identifiers bound to this external extension.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        token_ids: Vec<String>,
    },
}

/// Concise operational summary returned by Control Plane `"ext.list"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    /// Local mounted kebab-case extension identifier (`1..=30` `[a-z0-9-]`).
    pub id: ExtensionId,
    /// Global publisher-scoped package identifier (`Some` for supervised extensions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageId>,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional concise summary from `extension.toml` or the latest registration handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional `SemVer` version string from the manifest or latest handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional host platform target (`<os>-<arch>`) from the latest handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Optional negotiated Extension Plane `api_level`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_level: Option<u32>,
    /// `true` when the extension currently holds an active `WS /v1/extension` session.
    pub connected: bool,
    /// Active monotonic `ExtensionSession` epoch when connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// Most recent successful `WS /v1/extension` handshake timestamp in Unix epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    /// Control Plane namespaces declared by this extension at its latest handshake.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_namespaces: Vec<String>,
    /// Deduplicated, sorted versioned Control Plane [`InterfaceContract`]s exposed by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<InterfaceContract>,
    /// Deduplicated, sorted versioned [`SignalContract`]s advertised by this extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signal_contracts: Vec<SignalContract>,
    /// Declared `[contracts].provides` entries (sorted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<ContractId>,
    /// Declared `[contracts].requires` entries (sorted).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<ContractId>,
    /// Effective least-privilege permission boundary granted to this extension.
    pub permissions: ExtensionPermissions,
    /// Management posture (`Supervised` local daemon vs `External` sidecar / remote node).
    pub management: ExtensionManagement,
}

impl ExtensionSummary {
    /// Returns `true` when this extension is locally supervised by the server host.
    #[inline]
    #[must_use]
    pub const fn is_supervised(&self) -> bool {
        matches!(self.management, ExtensionManagement::Supervised { .. })
    }

    /// Returns `true` when this extension is an external sidecar or remote paired node.
    #[inline]
    #[must_use]
    pub const fn is_external(&self) -> bool {
        matches!(self.management, ExtensionManagement::External { .. })
    }
}

/// Detailed diagnostic view returned by Control Plane `"ext.get"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDetail {
    /// Concise live summary.
    pub summary: ExtensionSummary,
    /// Full validated `extension.toml` manifest (`Some` for locally supervised extensions, `None` for external peers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<ExtensionManifest>,
    /// Installation timestamp in Unix epoch milliseconds (`Some` for locally supervised extensions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at_ms: Option<i64>,
    /// Recent bounded `stderr` lines captured from the supervised process (omitted for extension callers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
}

/// Outcome returned by Control Plane `"ext.install"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionInstallResult {
    /// Installed extension summary after initial start/reconciliation.
    pub extension: ExtensionSummary,
    /// `true` when replacing an already-installed extension at the same mount `id`.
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

/// Outcome returned by Control Plane `"ext.rollback"` after restoring a 4-in-1 `.last-good/` snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRollbackResult {
    /// Restored extension summary after restart/reconciliation.
    pub extension: ExtensionSummary,
    /// Version that was active immediately before rollback.
    pub previous_version: String,
    /// Version restored from `.last-good/`.
    pub restored_version: String,
    /// Number of `StateStore["ext:<id>:*"]` keys restored from the snapshot.
    pub restored_state_keys: usize,
    /// `true` when the extension's private `data/` directory was restored from the snapshot.
    pub restored_data: bool,
}
