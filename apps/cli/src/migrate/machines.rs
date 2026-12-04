// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned `machines.toml` pre-flight schema inspector and forward migration pipeline for `om`.
//!
//! Runs before strict deserialization so a newer `machines.toml` (`schema_version > supported`)
//! reports an actionable upgrade error instead of a cryptic unknown-field parse error, and
//! future `v1 -> v2` upgrades preserve a sibling `.v<from>.bak` backup before atomic rewrite.

use std::fs;
use std::path::{Path, PathBuf};

use host::fs::write_bytes_atomic;

use crate::error::{CliError, Result};
use crate::store::MACHINES_SCHEMA_VERSION;

/// Outcome of checking or upgrading an on-disk `machines.toml` registry file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachinesMigrationOutcome {
    /// File was absent or already matched [`MACHINES_SCHEMA_VERSION`].
    Current,
    /// File was upgraded on disk after preserving a pre-upgrade backup.
    Upgraded {
        /// Original `schema_version` found on disk.
        from: u32,
        /// Target `schema_version` after migration.
        to: u32,
        /// Path to the preserved pre-upgrade backup copy.
        backup_path: PathBuf,
    },
}

/// In-memory result of inspecting and (when older) upgrading a raw `machines.toml` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMachinesToml {
    /// Original `schema_version` declared in `machines.toml`.
    pub from_version: u32,
    /// Target `schema_version` after any forward transforms.
    pub to_version: u32,
    /// Re-serialized upgraded TOML when `from_version < to_version`; `None` when already current.
    pub upgraded_toml: Option<String>,
}

/// Inspects `schema_version` in `raw` before strict deserialization, rejecting invalid (`0`) or
/// newer-than-supported versions cleanly and applying any registered forward step transforms.
pub fn prepare_machines_toml(raw: &str) -> Result<PreparedMachinesToml> {
    let mut table: toml::Table = toml::from_str(raw)
        .map_err(|err| CliError::Store(format!("invalid machines.toml syntax: {err}")))?;

    let from_version = extract_schema_version(&table)?;
    if from_version == 0 {
        return Err(CliError::Store(
            "machines.toml schema_version 0 is invalid; expected >= 1".to_owned(),
        ));
    }
    if from_version > MACHINES_SCHEMA_VERSION {
        return Err(CliError::Store(format!(
            "machines.toml schema_version {from_version} is newer than this om binary supports \
             (v{MACHINES_SCHEMA_VERSION}); please upgrade om"
        )));
    }
    if from_version == MACHINES_SCHEMA_VERSION {
        return Ok(PreparedMachinesToml {
            from_version,
            to_version: MACHINES_SCHEMA_VERSION,
            upgraded_toml: None,
        });
    }

    let mut current = from_version;
    while current < MACHINES_SCHEMA_VERSION {
        upgrade_machines_step(current, &mut table)?;
        current = current.saturating_add(1);
    }
    table.insert(
        "schema_version".to_owned(),
        toml::Value::Integer(i64::from(MACHINES_SCHEMA_VERSION)),
    );
    let rendered = toml::to_string_pretty(&table).map_err(|err| {
        CliError::Store(format!("serialize migrated machines.toml failed: {err}"))
    })?;
    Ok(PreparedMachinesToml {
        from_version,
        to_version: MACHINES_SCHEMA_VERSION,
        upgraded_toml: Some(rendered),
    })
}

/// Checks `path` when present on disk; if an older schema version is detected, saves a sibling
/// `machines.toml.v<from>.bak` copy and atomically rewrites `path` with the upgraded TOML.
pub fn migrate_machines_file_if_needed(path: &Path) -> Result<MachinesMigrationOutcome> {
    if !path.exists() {
        return Ok(MachinesMigrationOutcome::Current);
    }
    let raw = fs::read_to_string(path)
        .map_err(|err| CliError::Store(format!("failed to read '{}': {err}", path.display())))?;
    let prepared = prepare_machines_toml(&raw)?;
    let Some(upgraded) = prepared.upgraded_toml else {
        return Ok(MachinesMigrationOutcome::Current);
    };

    let backup_path = path.with_file_name(format!("machines.toml.v{}.bak", prepared.from_version));
    write_bytes_atomic(&backup_path, raw.as_bytes())?;
    write_bytes_atomic(path, upgraded.as_bytes())?;

    Ok(MachinesMigrationOutcome::Upgraded {
        from: prepared.from_version,
        to: prepared.to_version,
        backup_path,
    })
}

fn extract_schema_version(table: &toml::Table) -> Result<u32> {
    let Some(value) = table.get("schema_version") else {
        return Ok(MACHINES_SCHEMA_VERSION);
    };
    let Some(raw) = value.as_integer() else {
        return Err(CliError::Store(
            "machines.toml schema_version must be a positive integer".to_owned(),
        ));
    };
    u32::try_from(raw).map_err(|_| {
        CliError::Store(format!(
            "machines.toml schema_version {raw} is out of valid u32 range"
        ))
    })
}

fn upgrade_machines_step(from_version: u32, _table: &mut toml::Table) -> Result<()> {
    Err(CliError::Store(format!(
        "no machines.toml migration registered from schema_version {from_version} to {}",
        from_version.saturating_add(1)
    )))
}
