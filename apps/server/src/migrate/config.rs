// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned `config.toml` pre-flight schema inspector and forward migration adapter backed by
//! [`host::migrate`].
//!
//! Runs *before* strict `#[serde(deny_unknown_fields)]` deserialization so:
//! - Missing `schema_version` defaults to `1` (never silently skipping future `v1 -> v2` steps).
//! - A newer `config.toml` (`schema_version > CONFIG_SCHEMA_VERSION`) fails fast with an
//!   actionable upgrade error rather than a confusing unknown-field parse failure.
//! - Future `v1 -> v2 -> ...` upgrades preserve `<data-dir>/backups/config.toml.v<from>.bak`
//!   and rewrite `config.toml` atomically.

use std::path::Path;

use host::migrate::{
    PreparedToml, TomlMigrationError, TomlMigrationOutcome, TomlSchemaSpec,
    migrate_versioned_toml_file, prepare_versioned_toml,
};

use crate::config::CONFIG_SCHEMA_VERSION;
use crate::error::{Result, ServerError};

/// Result of checking or upgrading an on-disk `config.toml` file.
pub type ConfigMigrationOutcome = TomlMigrationOutcome;

/// In-memory result of inspecting and (when older) upgrading a raw `config.toml` document.
pub type PreparedConfigToml = PreparedToml;

const CONFIG_TOML_SPEC: TomlSchemaSpec<'static> = TomlSchemaSpec {
    file_label: "config.toml",
    binary_name: "oms",
    target_version: CONFIG_SCHEMA_VERSION,
};

/// Inspects `schema_version` in `raw` before strict deserialization, rejecting invalid (`0`) or
/// newer-than-supported versions cleanly and applying any registered forward step transforms.
pub fn prepare_config_toml(raw: &str) -> Result<PreparedConfigToml> {
    prepare_versioned_toml(raw, CONFIG_TOML_SPEC, upgrade_config_step).map_err(map_migration_error)
}

/// Checks `config_path` when present on disk; if an older schema version is detected, saves a
/// pre-upgrade copy in `backup_dir` and atomically writes the upgraded TOML.
pub fn migrate_config_file_if_needed(
    config_path: &Path,
    backup_dir: &Path,
) -> Result<ConfigMigrationOutcome> {
    migrate_versioned_toml_file(
        config_path,
        Some(backup_dir),
        CONFIG_TOML_SPEC,
        upgrade_config_step,
    )
    .map_err(map_migration_error)
}

fn upgrade_config_step(
    from_version: u32,
    _table: &mut toml::Table,
) -> std::result::Result<(), String> {
    Err(format!(
        "no config.toml migration registered from schema_version {from_version} to {}",
        from_version.saturating_add(1)
    ))
}

fn map_migration_error(err: TomlMigrationError) -> ServerError {
    match err {
        TomlMigrationError::InvalidVersion(msg) => ServerError::Validation(msg),
        err @ TomlMigrationError::NewerVersionUnsupported { .. } => {
            ServerError::Validation(err.to_string())
        }
        TomlMigrationError::Io(host_err) => ServerError::Host(host_err),
        other => ServerError::Config(other.to_string()),
    }
}
