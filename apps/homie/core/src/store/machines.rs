// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sensitivity-partitioned multi-machine profile registry (`machines.toml`) and strict `0600`
//! zeroized bearer token files (`tokens/<name>.token` and `tokens/<name>.workspace.token`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use host::fs::{
    ensure_secure_dir, verify_secret_file_permissions, write_bytes_atomic, write_secret_0600_atomic,
};
use proto::{MachineId, PlaneAccess, SourceId};
use serde::{Deserialize, Serialize};
use zeroize::ZeroizeOnDrop;

use crate::contract::MachineSummary;
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;

/// Current on-disk schema version for `machines.toml`.
pub const MACHINES_SCHEMA_VERSION: u32 = 1;

const MAX_MACHINE_NAME_LEN: usize = 64;
const MAX_MACHINE_LABEL_CHARS: usize = 64;

const MACHINES_HEADER: &str = "\
# O-Machine Homie paired server registry (non-secret metadata).\n\
# Bearer secrets live separately in strict 0600 files under tokens/<name>.token.\n\n";

/// Zeroized-on-drop bearer token secret with redacted [`fmt::Debug`] formatting.
#[derive(Clone, ZeroizeOnDrop)]
pub struct StoredToken(String);

impl StoredToken {
    /// Wraps a non-empty trimmed bearer token secret.
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let trimmed = raw.into().trim().to_owned();
        if trimmed.is_empty() {
            return Err(HomieError::InvalidArgument(
                "bearer token secret must not be empty".to_owned(),
            ));
        }
        Ok(Self(trimmed))
    }

    /// Borrows the raw bearer token secret for constructing an authenticated [`sdk::ClientConfig`].
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredToken([REDACTED])")
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

/// Validates that `name` is a safe single-segment machine profile alias
/// (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`) with no path separators or traversal segments.
pub fn validate_machine_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MACHINE_NAME_LEN {
        return Err(HomieError::InvalidArgument(format!(
            "machine name '{name}' must be 1..={MAX_MACHINE_NAME_LEN} ASCII characters"
        )));
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err(HomieError::InvalidArgument(
            "machine name must not be empty".to_owned(),
        ));
    };
    if !first.is_ascii_alphanumeric()
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(HomieError::InvalidArgument(format!(
            "machine name '{name}' must start with a letter/digit and contain only [A-Za-z0-9._-]"
        )));
    }
    Ok(trimmed)
}

/// Validates and normalizes an optional local UTF-8 machine nickname.
///
/// Empty or whitespace-only inputs normalize to `None` (clearing any custom label so the UI
/// falls back cleanly to the server identity display name or endpoint host).
pub fn normalize_machine_label(raw: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_MACHINE_LABEL_CHARS {
        return Err(HomieError::InvalidArgument(format!(
            "machine label must be at most {MAX_MACHINE_LABEL_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(HomieError::InvalidArgument(
            "machine label must not contain control characters".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Derives a clean, unique machine alias from an optional user preference or server hint.
pub fn derive_machine_name(
    preferred: Option<&str>,
    fallback_hint: &str,
    existing: &BTreeMap<String, MachineProfile>,
) -> Result<String> {
    if let Some(raw) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return validate_machine_name(raw).map(str::to_owned);
    }

    let mut base = String::new();
    for ch in fallback_hint.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || matches!(lower, '.' | '_' | '-') {
            base.push(lower);
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
        if base.len() >= 40 {
            break;
        }
    }
    let base = base.trim_matches(|c| matches!(c, '.' | '_' | '-'));
    let candidate_base = if base.is_empty() { "default" } else { base };

    if !existing.contains_key(candidate_base) {
        return Ok(candidate_base.to_owned());
    }
    for suffix in 2_u32..=9_999 {
        let candidate = format!("{candidate_base}-{suffix}");
        if !existing.contains_key(&candidate) {
            return Ok(candidate);
        }
    }
    Err(HomieError::Store(
        "could not derive unique machine alias after 9999 attempts".to_owned(),
    ))
}

/// Non-secret metadata for one paired O-Machine server stored in `machines.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineProfile {
    /// Verified immutable KERI cryptographic [`MachineId`] of the server (`None` only when
    /// connected directly to a server without identity verification).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<MachineId>,
    /// Ordered candidate HTTP(S) endpoints used for failover.
    pub endpoints: Vec<String>,
    /// Authoritative [`SourceId`] bound to this device's bearer token.
    pub source_id: SourceId,
    /// Human-readable device label recorded on the paired server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    /// Server-assigned token identifier.
    pub token_id: String,
    /// Optional user-assigned local nickname (UTF-8, independent of server identity and token filename).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional human-readable server display name from the verified identity profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional human-readable handle or domain alias from the verified identity profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Three-plane authorization mask granted to this paired device.
    pub planes: PlaneAccess,
    /// Pairing timestamp in Unix epoch milliseconds.
    pub paired_at_ms: i64,
    /// Last cryptographically verified `SignedIdentityProfile` version (`0` when unknown).
    #[serde(default)]
    pub profile_version: u64,
    /// Persisted opt-in allowing non-loopback plaintext `http://`/`ws://` for this paired server.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_insecure_http: bool,
    /// Dedicated `ExtensionId` (`ws-homie-<host>`) minted for Homie's optional workspace sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_extension_id: Option<String>,
}

impl MachineProfile {
    /// Projects this persisted profile into the UI-facing [`MachineSummary`] contract.
    pub fn to_summary(&self, name: &str, active: bool) -> MachineSummary {
        MachineSummary {
            name: name.to_owned(),
            label: self.label.clone(),
            machine_id: self
                .machine_id
                .as_ref()
                .map_or_else(String::new, |id| id.as_str().to_owned()),
            endpoint: self.endpoints.first().cloned().unwrap_or_default(),
            source_id: self.source_id.as_str().to_owned(),
            display_name: self.display_name.clone(),
            planes: self.planes.into(),
            active,
        }
    }
}

/// Complete serializable `machines.toml` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesConfig {
    /// Monotonic schema version (refuses newer unknown versions on load).
    #[serde(default = "default_machines_schema_version")]
    pub schema_version: u32,
    /// Active default machine alias, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    /// Named paired server profiles.
    #[serde(default)]
    pub machines: BTreeMap<String, MachineProfile>,
}

const fn default_machines_schema_version() -> u32 {
    MACHINES_SCHEMA_VERSION
}

impl Default for MachinesConfig {
    fn default() -> Self {
        Self {
            schema_version: MACHINES_SCHEMA_VERSION,
            active: None,
            machines: BTreeMap::new(),
        }
    }
}

/// Combined non-secret [`MachineProfile`] and verified `0600` [`StoredToken`].
#[derive(Debug, Clone)]
pub struct LoadedMachine {
    /// Local profile alias.
    pub name: String,
    /// Non-secret profile metadata.
    pub profile: MachineProfile,
    /// Zeroized-on-drop bearer token secret.
    pub token: StoredToken,
}

/// Returns the canonical path `tokens/<name>.token` after validating `name`.
pub fn token_file_path(layout: &HomieLayout, name: &str) -> Result<PathBuf> {
    let valid = validate_machine_name(name)?;
    Ok(layout.tokens_dir().join(format!("{valid}.token")))
}

/// Returns the canonical path `tokens/<name>.workspace.token` after validating `name`.
pub fn workspace_token_file_path(layout: &HomieLayout, name: &str) -> Result<PathBuf> {
    let valid = validate_machine_name(name)?;
    Ok(layout.tokens_dir().join(format!("{valid}.workspace.token")))
}

/// Loads `machines.toml`, returning an empty config when absent.
pub fn load_machines_config(layout: &HomieLayout) -> Result<MachinesConfig> {
    let path = layout.machines_path();
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MachinesConfig::default());
        }
        Err(err) => {
            return Err(HomieError::Store(format!(
                "failed to read '{}': {err}",
                path.display()
            )));
        }
    };

    let parsed: MachinesConfig = toml::from_str(&raw)
        .map_err(|err| HomieError::Store(format!("invalid '{}': {err}", path.display())))?;
    if parsed.schema_version > MACHINES_SCHEMA_VERSION {
        return Err(HomieError::Store(format!(
            "'{}' schema_version {} is newer than supported version {MACHINES_SCHEMA_VERSION}; upgrade Homie before opening",
            path.display(),
            parsed.schema_version
        )));
    }
    Ok(parsed)
}

/// Atomically persists `machines.toml` under `layout.root_dir()` (`0700`).
pub fn save_machines_config(layout: &HomieLayout, config: &MachinesConfig) -> Result<()> {
    ensure_secure_dir(layout.root_dir()).map_err(|err| HomieError::Store(err.to_string()))?;
    let body = toml::to_string_pretty(config)
        .map_err(|err| HomieError::Store(format!("failed to encode machines.toml: {err}")))?;
    let mut bytes = Vec::with_capacity(MACHINES_HEADER.len() + body.len());
    bytes.extend_from_slice(MACHINES_HEADER.as_bytes());
    bytes.extend_from_slice(body.as_bytes());
    write_bytes_atomic(&layout.machines_path(), &bytes)
        .map_err(|err| HomieError::Store(err.to_string()))
}

/// Writes a bearer secret atomically with strict `0600` permissions under `tokens/` (`0700`).
pub fn write_token_file(layout: &HomieLayout, path: &Path, token: &StoredToken) -> Result<()> {
    ensure_secure_dir(layout.root_dir()).map_err(|err| HomieError::Store(err.to_string()))?;
    ensure_secure_dir(layout.tokens_dir()).map_err(|err| HomieError::Store(err.to_string()))?;
    write_secret_0600_atomic(path, token.as_str().as_bytes())
        .map_err(|err| HomieError::Store(err.to_string()))
}

/// Reads and verifies a strict `0600` bearer token file.
pub fn read_token_file(path: &Path) -> Result<StoredToken> {
    verify_secret_file_permissions(path).map_err(|err| HomieError::Store(err.to_string()))?;
    let raw = fs::read_to_string(path).map_err(|err| {
        HomieError::Store(format!("failed to read token '{}': {err}", path.display()))
    })?;
    StoredToken::new(raw)
}

/// Removes a token file cleanly if it exists (idempotent).
pub fn delete_token_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(HomieError::Store(format!(
            "failed to remove token '{}': {err}",
            path.display()
        ))),
    }
}
