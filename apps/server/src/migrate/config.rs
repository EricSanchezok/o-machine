// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned `config.toml` pre-flight schema inspector and forward migration pipeline.
//!
//! Runs *before* strict `#[serde(deny_unknown_fields)]` deserialization so:
//! - A newer `config.toml` (`schema_version > CONFIG_SCHEMA_VERSION`) fails fast with an
//!   actionable upgrade error rather than a confusing unknown-field parse failure.
//! - Future `v1 -> v2 -> ...` upgrades transform the TOML table step-by-step, preserve a backup
//!   copy under `<data-dir>/backups/config.toml.v<from>.bak`, and rewrite `config.toml` atomically.

use std::fs;
use std::path::{Path, PathBuf};

use host::fs::{ensure_secure_dir, write_bytes_atomic};

use crate::config::CONFIG_SCHEMA_VERSION;
use crate::error::{Result, ServerError};

/// Result of checking or upgrading an on-disk `config.toml` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigMigrationOutcome {
    /// File was absent or already matched [`CONFIG_SCHEMA_VERSION`] (left untouched).
    Current,
    /// File was upgraded on disk after saving a backup snapshot.
    Upgraded {
        /// Original `schema_version` found on disk.
        from: u32,
        /// Upgraded target `schema_version`.
        to: u32,
        /// Path to the preserved pre-upgrade copy.
        backup_path: PathBuf,
    },
}

/// In-memory result of inspecting and (when older) upgrading a raw `config.toml` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedConfigToml {
    /// Original `schema_version` declared in the TOML header (defaults to `1` when omitted).
    pub from_version: u32,
    /// Target `schema_version` after any forward transforms.
    pub to_version: u32,
    /// Re-serialized upgraded TOML when `from_version < to_version`; `None` when already current.
    pub upgraded_toml: Option<String>,
}

/// Inspects `schema_version` in `raw` before strict deserialization, rejecting invalid (`0`) or
/// newer-than-supported versions cleanly and applying any registered forward step transforms.
pub fn prepare_config_toml(raw: &str) -> Result<PreparedConfigToml> {
    let mut table: toml::Table = toml::from_str(raw)
        .map_err(|err| ServerError::Config(format!("invalid TOML configuration: {err}")))?;

    let from_version = extract_schema_version(&table)?;
    if from_version == 0 {
        return Err(ServerError::Validation(
            "config.toml schema_version 0 is invalid; expected >= 1".to_owned(),
        ));
    }
    if from_version > CONFIG_SCHEMA_VERSION {
        return Err(ServerError::Validation(format!(
            "config.toml schema_version {from_version} is newer than this oms binary supports \
             (v{CONFIG_SCHEMA_VERSION}); please upgrade oms"
        )));
    }
    if from_version == CONFIG_SCHEMA_VERSION {
        return Ok(PreparedConfigToml {
            from_version,
            to_version: CONFIG_SCHEMA_VERSION,
            upgraded_toml: None,
        });
    }

    let mut current = from_version;
    while current < CONFIG_SCHEMA_VERSION {
        upgrade_config_step(current, &mut table)?;
        current = current.saturating_add(1);
    }
    table.insert(
        "schema_version".to_owned(),
        toml::Value::Integer(i64::from(CONFIG_SCHEMA_VERSION)),
    );
    let rendered = toml::to_string_pretty(&table).map_err(|err| {
        ServerError::Config(format!("serialize migrated config.toml failed: {err}"))
    })?;
    Ok(PreparedConfigToml {
        from_version,
        to_version: CONFIG_SCHEMA_VERSION,
        upgraded_toml: Some(rendered),
    })
}

/// Checks `config_path` when present on disk; if an older schema version is detected, saves a
/// pre-upgrade copy in `backup_dir` and atomically writes the upgraded TOML.
pub fn migrate_config_file_if_needed(
    config_path: &Path,
    backup_dir: &Path,
) -> Result<ConfigMigrationOutcome> {
    if !config_path.exists() {
        return Ok(ConfigMigrationOutcome::Current);
    }
    let raw = fs::read_to_string(config_path).map_err(|err| {
        ServerError::Config(format!("failed to read '{}': {err}", config_path.display()))
    })?;
    let prepared = prepare_config_toml(&raw)?;
    let Some(upgraded) = prepared.upgraded_toml else {
        return Ok(ConfigMigrationOutcome::Current);
    };

    ensure_secure_dir(backup_dir)?;
    let backup_path = backup_dir.join(format!("config.toml.v{}.bak", prepared.from_version));
    write_bytes_atomic(&backup_path, raw.as_bytes())?;
    write_bytes_atomic(config_path, upgraded.as_bytes())?;

    Ok(ConfigMigrationOutcome::Upgraded {
        from: prepared.from_version,
        to: prepared.to_version,
        backup_path,
    })
}

fn extract_schema_version(table: &toml::Table) -> Result<u32> {
    let Some(value) = table.get("schema_version") else {
        return Ok(CONFIG_SCHEMA_VERSION);
    };
    let Some(raw) = value.as_integer() else {
        return Err(ServerError::Validation(
            "config.toml schema_version must be a positive integer".to_owned(),
        ));
    };
    u32::try_from(raw).map_err(|_| {
        ServerError::Validation(format!(
            "config.toml schema_version {raw} is out of valid u32 range"
        ))
    })
}

fn upgrade_config_step(from_version: u32, _table: &mut toml::Table) -> Result<()> {
    Err(ServerError::Config(format!(
        "no config.toml migration registered from schema_version {from_version} to {}",
        from_version.saturating_add(1)
    )))
}
