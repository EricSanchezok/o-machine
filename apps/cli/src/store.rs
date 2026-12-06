// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-machine profile registry (`machines.toml`) and isolated `0600` bearer token store
//! (`tokens/<name>.token`, zeroized on drop) for `o-machine`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use host::fs::{verify_secret_file_permissions, write_bytes_atomic, write_secret_0600_atomic};
use proto::{MachineId, PlaneAccess, SourceId};
use sdk::PairedClient;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize as _, ZeroizeOnDrop};

use crate::error::{CliError, Result};
use crate::layout::{ClientLayout, validate_machine_name};

/// Current schema version for `machines.toml`.
pub const MACHINES_SCHEMA_VERSION: u32 = 1;

const MACHINES_HEADER: &str = "\
# O-Machine CLI paired machine registry (non-secret metadata).\n\
# Bearer secrets are stored separately in strict 0600 files under tokens/<name>.token.\n\n";

/// Zeroized-on-drop bearer token secret with redacted `Debug` formatting.
#[derive(Clone, ZeroizeOnDrop)]
pub struct StoredToken(String);

impl StoredToken {
    /// Wraps a non-empty bearer token secret.
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let secret = raw.into().trim().to_owned();
        if secret.is_empty() {
            return Err(CliError::Store("bearer token secret is empty".to_owned()));
        }
        Ok(Self(secret))
    }

    /// Exposes the raw bearer token secret for constructing an authenticated [`sdk::ClientConfig`].
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredToken([REDACTED])")
    }
}

/// Non-secret metadata for one paired O-Machine server stored in `machines.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineProfile {
    /// Verified immutable KERI cryptographic [`MachineId`] of the server.
    pub machine_id: MachineId,
    /// Ordered candidate HTTP(S) endpoints used for sticky failover.
    pub endpoints: Vec<String>,
    /// Authoritative [`SourceId`] bound to this device's bearer token.
    pub source_id: SourceId,
    /// Human-readable label recorded for this device on the paired server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    /// Server-assigned token identifier (used for auditing or single-device revocation).
    pub token_id: String,
    /// Optional human-readable server display name from the verified identity profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional human-readable handle or domain alias from the verified identity profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Three-plane authorization mask granted to this paired device.
    pub planes: PlaneAccess,
    /// Pairing timestamp in Unix epoch milliseconds.
    pub paired_at: i64,
    /// Last cryptographically verified `SignedIdentityProfile` version (`0` when unknown).
    #[serde(default)]
    pub profile_version: u64,
    /// Persisted opt-in allowing non-loopback plaintext `http://`/`ws://` for this paired server.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_insecure_http: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Top-level `machines.toml` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesConfig {
    /// Configuration schema version (currently `1`).
    pub schema_version: u32,
    /// Persistent human-readable label identifying this workstation across paired servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    /// Default target machine alias when `--machine` / `OMACHINE_MACHINE` is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_machine: Option<String>,
    /// Named paired server profiles sorted deterministically by alias.
    #[serde(default)]
    pub machines: BTreeMap<String, MachineProfile>,
}

impl Default for MachinesConfig {
    fn default() -> Self {
        Self {
            schema_version: MACHINES_SCHEMA_VERSION,
            device_label: None,
            active_machine: None,
            machines: BTreeMap::new(),
        }
    }
}

/// Loaded paired machine entry (non-secret profile + `0600` bearer token).
#[derive(Debug, Clone)]
pub struct LoadedMachine {
    /// Local profile alias key in `machines.toml`.
    pub name: String,
    /// Verified non-secret machine metadata.
    pub profile: MachineProfile,
    /// Isolated `0600` bearer token secret.
    pub token: StoredToken,
}

/// Persistent manager for `machines.toml` and `0600 tokens/<name>.token`.
#[derive(Debug, Clone)]
pub struct MachineStore {
    layout: ClientLayout,
}

impl MachineStore {
    /// Creates a [`MachineStore`] backed by `layout`.
    #[must_use]
    pub fn from_layout(layout: &ClientLayout) -> Self {
        Self {
            layout: layout.clone(),
        }
    }

    /// Underlying [`ClientLayout`].
    #[inline]
    #[must_use]
    pub fn layout(&self) -> &ClientLayout {
        &self.layout
    }

    /// Loads `machines.toml` (returning an empty default when absent), checking `schema_version`
    /// and executing any registered forward migration in a single file read before strict
    /// deserialization.
    pub fn load_config(&self) -> Result<MachinesConfig> {
        let path = self.layout.machines_config_path();
        if !path.exists() {
            return Ok(MachinesConfig::default());
        }
        let (raw, _) = crate::migrate::load_and_migrate_machines_file(&path)?;
        let cfg: MachinesConfig = toml::from_str(&raw).map_err(|err| {
            CliError::Store(format!("invalid TOML in '{}': {err}", path.display()))
        })?;
        if cfg.schema_version != MACHINES_SCHEMA_VERSION {
            return Err(CliError::Store(format!(
                "unsupported machines.toml schema_version {} (expected {MACHINES_SCHEMA_VERSION})",
                cfg.schema_version
            )));
        }
        Ok(cfg)
    }

    /// Saves a newly paired server profile and its `0600` bearer token, returning the chosen alias.
    ///
    /// When `requested_name` is `None`, derives a clean alias from the verified profile's `handle`
    /// or `display_name` (falling back to `"default"`), reusing an existing alias if the exact
    /// same `MachineId` is already stored.
    pub fn save_paired_machine(
        &self,
        paired: &PairedClient,
        requested_name: Option<&str>,
        allow_insecure_http: bool,
        now_ms: i64,
    ) -> Result<(String, MachineProfile)> {
        self.layout.ensure_directories()?;
        let mut cfg = self.load_config()?;

        let alias = match requested_name {
            Some(explicit) => validate_machine_name(explicit)?.to_owned(),
            None => resolve_default_alias(&cfg, paired),
        };

        let mut endpoints = paired.client.endpoints();
        if endpoints.is_empty() {
            endpoints.clone_from(&paired.identity.profile.profile.endpoints);
        }
        // Only persist `allow_insecure_http = true` when at least one saved endpoint actually
        // requires non-loopback plaintext HTTP so HTTPS/loopback pairings stay hardened by default.
        let needs_insecure_http = endpoints
            .iter()
            .any(|ep| !sdk::is_secure_or_loopback_endpoint(ep));
        let profile = MachineProfile {
            machine_id: paired.machine_id.clone(),
            endpoints,
            source_id: paired.source_id.clone(),
            device_label: paired.label.clone(),
            token_id: paired.token_id.clone(),
            display_name: paired.identity.profile.profile.display_name.clone(),
            handle: paired.identity.profile.profile.handle.clone(),
            planes: paired.planes,
            paired_at: now_ms,
            profile_version: paired.identity.profile.profile.version,
            allow_insecure_http: allow_insecure_http && needs_insecure_http,
        };

        let token_path = self.layout.token_path(&alias)?;
        let mut token_body = format!("{}\n", paired.token.trim());
        let write_res = write_secret_0600_atomic(&token_path, token_body.as_bytes());
        token_body.zeroize();
        write_res?;

        if cfg.device_label.is_none()
            && let Some(label) = &paired.label
        {
            cfg.device_label = Some(label.clone());
        }
        cfg.machines.insert(alias.clone(), profile.clone());
        cfg.active_machine = Some(alias.clone());
        self.save_config_atomic(&cfg)?;
        Ok((alias, profile))
    }

    /// Loads one named machine profile (or the active default when `name` is `None`) together with
    /// its `0600`-verified bearer token.
    pub fn load_machine(&self, name: Option<&str>) -> Result<LoadedMachine> {
        let cfg = self.load_config()?;
        let resolved_name = match name {
            Some(explicit) => validate_machine_name(explicit)?.to_owned(),
            None => cfg
                .active_machine
                .clone()
                .or_else(|| {
                    (cfg.machines.len() == 1)
                        .then(|| cfg.machines.keys().next().cloned())
                        .flatten()
                })
                .ok_or_else(|| {
                    CliError::Config(
                        "no paired O-Machine configured yet; run `om pair join <uri>` \
                         (or pass --endpoint and --token)"
                            .to_owned(),
                    )
                })?,
        };

        let profile = cfg.machines.get(&resolved_name).cloned().ok_or_else(|| {
            CliError::Store(format!(
                "machine profile '{resolved_name}' not found; run `om machine list`"
            ))
        })?;

        let token_path = self.layout.token_path(&resolved_name)?;
        let token = read_token_0600(&token_path)?;
        Ok(LoadedMachine {
            name: resolved_name,
            profile,
            token,
        })
    }

    /// Switches `active_machine` in `machines.toml` to an existing paired profile.
    pub fn set_active(&self, name: &str) -> Result<MachineProfile> {
        let clean = validate_machine_name(name)?;
        let mut cfg = self.load_config()?;
        let Some(profile) = cfg.machines.get(clean).cloned() else {
            return Err(CliError::Store(format!(
                "machine profile '{clean}' not found; run `om machine list`"
            )));
        };
        cfg.active_machine = Some(clean.to_owned());
        self.save_config_atomic(&cfg)?;
        Ok(profile)
    }

    /// Removes a paired profile from `machines.toml` and deletes its local `0600` token file.
    ///
    /// Note: removing a local profile does not revoke the token on the remote server; use
    /// `om token revoke <id>` beforehand if you want server-side revocation.
    pub fn remove_machine(&self, name: &str) -> Result<MachineProfile> {
        let clean = validate_machine_name(name)?;
        let mut cfg = self.load_config()?;
        let Some(removed) = cfg.machines.remove(clean) else {
            return Err(CliError::Store(format!(
                "machine profile '{clean}' not found; run `om machine list`"
            )));
        };
        if cfg.active_machine.as_deref() == Some(clean) {
            cfg.active_machine = cfg.machines.keys().next().cloned();
        }
        let token_path = self.layout.token_path(clean)?;
        if token_path.exists() {
            fs::remove_file(&token_path)?;
        }
        self.save_config_atomic(&cfg)?;
        Ok(removed)
    }

    /// Refreshes cached profile metadata (`display_name`, `handle`, `endpoints`, `profile_version`)
    /// for a stored alias after cryptographic verification, rejecting profile version downgrades
    /// and automatically clearing `allow_insecure_http` once all endpoints are HTTPS or loopback.
    pub fn refresh_identity_metadata(
        &self,
        name: &str,
        display_name: Option<String>,
        handle: Option<String>,
        endpoints: &[String],
        profile_version: Option<u64>,
    ) -> Result<()> {
        let clean = validate_machine_name(name)?;
        let mut cfg = self.load_config()?;
        let Some(entry) = cfg.machines.get_mut(clean) else {
            return Ok(());
        };
        if let Some(version) = profile_version
            && version < entry.profile_version
        {
            return Ok(());
        }
        entry.display_name = display_name;
        entry.handle = handle;
        if !endpoints.is_empty() {
            entry.endpoints = endpoints.to_vec();
            if entry.allow_insecure_http
                && entry
                    .endpoints
                    .iter()
                    .all(|ep| sdk::is_secure_or_loopback_endpoint(ep))
            {
                entry.allow_insecure_http = false;
            }
        }
        if let Some(version) = profile_version {
            entry.profile_version = entry.profile_version.max(version);
        }
        self.save_config_atomic(&cfg)
    }

    /// Atomically replaces a stored machine profile's `0600` bearer token secret and `token_id`
    /// after a successful server-side `token.rotate`.
    pub fn replace_machine_token(
        &self,
        name: &str,
        new_token_id: &str,
        new_token_secret: &str,
    ) -> Result<()> {
        let clean = validate_machine_name(name)?;
        let mut cfg = self.load_config()?;
        let Some(entry) = cfg.machines.get_mut(clean) else {
            return Err(CliError::Store(format!(
                "machine profile '{clean}' not found; run `om machine list`"
            )));
        };
        let trimmed_secret = new_token_secret.trim();
        if trimmed_secret.is_empty() {
            return Err(CliError::Store(
                "replacement bearer token secret is empty".to_owned(),
            ));
        }
        let token_path = self.layout.token_path(clean)?;
        let mut body = format!("{trimmed_secret}\n");
        let write_res = write_secret_0600_atomic(&token_path, body.as_bytes());
        body.zeroize();
        write_res?;

        new_token_id.clone_into(&mut entry.token_id);
        self.save_config_atomic(&cfg)
    }

    fn save_config_atomic(&self, cfg: &MachinesConfig) -> Result<()> {
        self.layout.ensure_directories()?;
        let body = toml::to_string_pretty(cfg)
            .map_err(|err| CliError::Store(format!("serialize machines.toml failed: {err}")))?;
        let rendered = format!("{MACHINES_HEADER}{body}");
        write_bytes_atomic(&self.layout.machines_config_path(), rendered.as_bytes())?;
        Ok(())
    }
}

fn read_token_0600(path: &Path) -> Result<StoredToken> {
    if !path.exists() {
        return Err(CliError::Store(format!(
            "bearer token file '{}' is missing; re-pair with `om pair join <uri>`",
            path.display()
        )));
    }
    verify_secret_file_permissions(path)?;
    let mut raw = fs::read_to_string(path)
        .map_err(|err| CliError::Store(format!("cannot read '{}': {err}", path.display())))?;
    let res = StoredToken::new(raw.as_str());
    raw.zeroize();
    res
}

fn resolve_default_alias(cfg: &MachinesConfig, paired: &PairedClient) -> String {
    // Re-pairing an already known MachineId updates its existing alias cleanly.
    if let Some((existing_name, _)) = cfg
        .machines
        .iter()
        .find(|(_, profile)| profile.machine_id == paired.machine_id)
    {
        return existing_name.clone();
    }

    let candidate = paired
        .identity
        .profile
        .profile
        .handle
        .as_deref()
        .or(paired.identity.profile.profile.display_name.as_deref())
        .and_then(slugify_alias)
        .unwrap_or_else(|| "default".to_owned());

    if !cfg.machines.contains_key(&candidate) {
        return candidate;
    }
    for idx in 2_u32..=999 {
        let numbered = format!("{candidate}-{idx}");
        if !cfg.machines.contains_key(&numbered) {
            return numbered;
        }
    }
    format!(
        "machine-{}",
        paired.machine_id.as_ref().get(..8).unwrap_or("x")
    )
}

fn slugify_alias(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.' || c == '_');
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(48).collect();
    validate_machine_name(&truncated).ok().map(str::to_owned)
}
