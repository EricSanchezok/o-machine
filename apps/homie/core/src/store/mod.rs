// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durable local persistence facade for `apps/homie` (`~/.o-machine-homie/`).
//!
//! Partitions non-secret preferences (`settings.toml`) and paired server metadata
//! (`machines.toml`) strictly from `0600` zeroized bearer secrets (`tokens/*.token`), kept 100%
//! self-contained inside `apps/homie/core` with zero modifications to `crates/sdk` or `apps/cli`.

mod answers;
pub(crate) use answers::AnswerScope;
pub mod machines;
pub mod settings;

use std::path::PathBuf;

use crate::contract::MachineSummary;
use crate::error::{HomieError, Result};
use crate::layout::HomieLayout;

pub use machines::{
    LoadedMachine, MACHINES_SCHEMA_VERSION, MachineProfile, MachinesConfig, StoredToken,
    derive_machine_name, normalize_machine_label, validate_machine_name,
};
pub use settings::{PersistedSettings, PersistedWorkspacePrefs, SETTINGS_SCHEMA_VERSION};

/// Durable local store anchored at [`HomieLayout`].
#[derive(Debug, Clone)]
pub struct HomieStore {
    layout: HomieLayout,
}

impl HomieStore {
    /// Constructs a [`HomieStore`] bound to `layout`.
    pub const fn new(layout: HomieLayout) -> Self {
        Self { layout }
    }

    /// Returns the underlying [`HomieLayout`].
    #[inline]
    pub const fn layout(&self) -> &HomieLayout {
        &self.layout
    }

    /// Loads `settings.toml` (falling back to defaults when absent).
    pub fn load_settings(&self) -> Result<PersistedSettings> {
        settings::load_settings(&self.layout)
    }

    /// Atomically persists `settings.toml`.
    pub fn save_settings(&self, doc: &PersistedSettings) -> Result<()> {
        settings::save_settings(&self.layout, doc)
    }

    /// Loads `machines.toml` (returning an empty registry when absent).
    pub fn load_machines(&self) -> Result<MachinesConfig> {
        machines::load_machines_config(&self.layout)
    }

    /// Lists UI-safe non-secret summaries of all paired machines in deterministic key order.
    pub fn list_machine_summaries(&self) -> Result<(Option<String>, Vec<MachineSummary>)> {
        let cfg = self.load_machines()?;
        let active = cfg.active.clone();
        let summaries = cfg
            .machines
            .iter()
            .map(|(name, profile)| {
                let is_active = active.as_deref() == Some(name.as_str());
                profile.to_summary(name, is_active)
            })
            .collect();
        Ok((active, summaries))
    }

    /// Saves a paired machine profile and its strict `0600` bearer token atomically.
    pub fn upsert_machine(
        &self,
        name: &str,
        profile: MachineProfile,
        token: &StoredToken,
        make_active: bool,
    ) -> Result<String> {
        let valid = validate_machine_name(name)?.to_owned();
        let token_path = machines::token_file_path(&self.layout, &valid)?;
        machines::write_token_file(&self.layout, &token_path, token)?;

        let mut cfg = self.load_machines()?;
        let previous = cfg.machines.insert(valid.clone(), profile);
        if make_active || cfg.active.is_none() {
            cfg.active = Some(valid.clone());
        }
        machines::save_machines_config(&self.layout, &cfg)?;
        if let Some(old) = previous {
            let scope = AnswerScope::for_pairing(&valid, &old);
            if cfg
                .machines
                .get(&valid)
                .is_some_and(|new| scope != AnswerScope::for_pairing(&valid, new))
            {
                self.remove_answer_choices(&scope)?;
            }
        }
        Ok(valid)
    }

    /// Loads a specific paired machine and its verified `0600` bearer secret.
    pub fn load_machine(&self, name: &str) -> Result<LoadedMachine> {
        let valid = validate_machine_name(name)?;
        let cfg = self.load_machines()?;
        let profile = cfg
            .machines
            .get(valid)
            .cloned()
            .ok_or_else(|| HomieError::NotFound(format!("paired machine '{valid}'")))?;
        let token_path = machines::token_file_path(&self.layout, valid)?;
        let token = machines::read_token_file(&token_path)?;
        Ok(LoadedMachine {
            name: valid.to_owned(),
            profile,
            token,
        })
    }

    /// Loads the active paired machine if one is configured.
    pub fn load_active_machine(&self) -> Result<Option<LoadedMachine>> {
        let cfg = self.load_machines()?;
        let Some(active) = cfg.active else {
            return Ok(None);
        };
        if !cfg.machines.contains_key(&active) {
            return Ok(None);
        }
        self.load_machine(&active).map(Some)
    }

    /// Switches the active paired machine in `machines.toml` and returns its loaded credentials.
    pub fn select_machine(&self, name: &str) -> Result<LoadedMachine> {
        let valid = validate_machine_name(name)?;
        let mut cfg = self.load_machines()?;
        if !cfg.machines.contains_key(valid) {
            return Err(HomieError::NotFound(format!("paired machine '{valid}'")));
        }
        cfg.active = Some(valid.to_owned());
        machines::save_machines_config(&self.layout, &cfg)?;
        self.load_machine(valid)
    }

    /// Deletes a paired machine profile and both its device and workspace `0600` token files.
    /// Returns the new active machine name (if another paired machine remains).
    pub fn remove_machine(&self, name: &str) -> Result<Option<String>> {
        let valid = validate_machine_name(name)?;
        let mut cfg = self.load_machines()?;
        let Some(profile) = cfg.machines.remove(valid) else {
            return Err(HomieError::NotFound(format!("paired machine '{valid}'")));
        };
        if cfg.active.as_deref() == Some(valid) {
            cfg.active = cfg.machines.keys().next().cloned();
        }
        machines::save_machines_config(&self.layout, &cfg)?;

        let token_path = machines::token_file_path(&self.layout, valid)?;
        let ws_token_path = machines::workspace_token_file_path(&self.layout, valid)?;
        machines::delete_token_file_if_exists(&token_path)?;
        machines::delete_token_file_if_exists(&ws_token_path)?;
        self.remove_answer_choices(&AnswerScope::for_pairing(valid, &profile))?;
        Ok(cfg.active)
    }

    /// Updates or clears the local user-assigned display label for a paired machine profile
    /// atomically without modifying its `0600` bearer token file.
    pub fn rename_machine(&self, name: &str, label: Option<&str>) -> Result<()> {
        let valid = validate_machine_name(name)?;
        let normalized = normalize_machine_label(label)?;
        let mut cfg = self.load_machines()?;
        let profile = cfg
            .machines
            .get_mut(valid)
            .ok_or_else(|| HomieError::NotFound(format!("paired machine '{valid}'")))?;
        if profile.label != normalized {
            profile.label = normalized;
            machines::save_machines_config(&self.layout, &cfg)?;
        }
        Ok(())
    }

    /// Persists verified server identity profile updates (endpoints, display name, handle, version).
    pub fn update_machine_identity(
        &self,
        name: &str,
        profile_version: u64,
        display_name: Option<String>,
        handle: Option<String>,
        endpoints: &[String],
    ) -> Result<()> {
        let valid = validate_machine_name(name)?;
        let mut cfg = self.load_machines()?;
        let Some(profile) = cfg.machines.get_mut(valid) else {
            return Ok(());
        };
        if profile_version >= profile.profile_version {
            let mut changed = profile.profile_version != profile_version;
            profile.profile_version = profile_version;
            if let Some(next_name) = display_name
                && profile.display_name.as_deref() != Some(next_name.as_str())
            {
                profile.display_name = Some(next_name);
                changed = true;
            }
            if let Some(next_handle) = handle
                && profile.handle.as_deref() != Some(next_handle.as_str())
            {
                profile.handle = Some(next_handle);
                changed = true;
            }
            if !endpoints.is_empty() && profile.endpoints != endpoints {
                profile.endpoints = endpoints.to_vec();
                changed = true;
            }
            if changed {
                machines::save_machines_config(&self.layout, &cfg)?;
            }
        }
        Ok(())
    }

    /// Persists a dedicated `ExtensionId` and `0600` least-privilege sidecar token for `machine_name`.
    pub fn save_workspace_token(
        &self,
        machine_name: &str,
        extension_id: &str,
        token: &StoredToken,
    ) -> Result<PathBuf> {
        let valid = validate_machine_name(machine_name)?;
        let path = machines::workspace_token_file_path(&self.layout, valid)?;
        machines::write_token_file(&self.layout, &path, token)?;

        let mut cfg = self.load_machines()?;
        if let Some(profile) = cfg.machines.get_mut(valid) {
            profile.workspace_extension_id = Some(extension_id.to_owned());
            machines::save_machines_config(&self.layout, &cfg)?;
        }
        Ok(path)
    }

    /// Returns both the path and loaded secret of an existing verified `0600` workspace sidecar
    /// token file, if present.
    pub fn existing_workspace_token(
        &self,
        machine_name: &str,
    ) -> Result<Option<(PathBuf, StoredToken)>> {
        let valid = validate_machine_name(machine_name)?;
        let path = machines::workspace_token_file_path(&self.layout, valid)?;
        if !path.exists() {
            return Ok(None);
        }
        let token = machines::read_token_file(&path)?;
        Ok(Some((path, token)))
    }
}
