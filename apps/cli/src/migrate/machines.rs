// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned `machines.toml` pre-flight schema inspector and forward migration adapter backed by
//! [`host::migrate`].
//!
//! Runs before strict deserialization so:
//! - Missing `schema_version` defaults to `1` (never silently skipping future `v1 -> v2` steps).
//! - A newer `machines.toml` (`schema_version > supported`) reports an actionable upgrade error
//!   instead of a cryptic unknown-field parse error.
//! - Future `v1 -> v2` upgrades preserve a sibling `machines.toml.v<from>.bak` before atomic rewrite.

use std::path::Path;

use host::migrate::{
    PreparedToml, TomlMigrationError, TomlMigrationOutcome, TomlSchemaSpec,
    load_and_migrate_versioned_toml, migrate_versioned_toml_file, prepare_versioned_toml,
};

use crate::error::{CliError, Result};
use crate::store::MACHINES_SCHEMA_VERSION;

/// Outcome of checking or upgrading an on-disk `machines.toml` registry file.
pub type MachinesMigrationOutcome = TomlMigrationOutcome;

/// In-memory result of inspecting and (when older) upgrading a raw `machines.toml` document.
pub type PreparedMachinesToml = PreparedToml;

const MACHINES_TOML_SPEC: TomlSchemaSpec<'static> = TomlSchemaSpec {
    file_label: "machines.toml",
    binary_name: "om",
    target_version: MACHINES_SCHEMA_VERSION,
};

/// Inspects `schema_version` in `raw` before strict deserialization, rejecting invalid (`0`) or
/// newer-than-supported versions cleanly and applying any registered forward step transforms.
pub fn prepare_machines_toml(raw: &str) -> Result<PreparedMachinesToml> {
    prepare_versioned_toml(raw, MACHINES_TOML_SPEC, upgrade_machines_step)
        .map_err(map_migration_error)
}

/// Checks `path` when present on disk; if an older schema version is detected, saves a sibling
/// `machines.toml.v<from>.bak` copy and atomically rewrites `path` with the upgraded TOML.
pub fn migrate_machines_file_if_needed(path: &Path) -> Result<MachinesMigrationOutcome> {
    migrate_versioned_toml_file(path, None, MACHINES_TOML_SPEC, upgrade_machines_step)
        .map_err(map_migration_error)
}

/// Reads `path` once, performs any needed forward migration (writing a sibling `.bak` copy and
/// atomic rewrite), and returns the ready-to-deserialize TOML text alongside its outcome.
pub fn load_and_migrate_machines_file(path: &Path) -> Result<(String, MachinesMigrationOutcome)> {
    load_and_migrate_versioned_toml(path, None, MACHINES_TOML_SPEC, upgrade_machines_step)
        .map_err(map_migration_error)
}

fn upgrade_machines_step(
    from_version: u32,
    _table: &mut toml::Table,
) -> std::result::Result<(), String> {
    Err(format!(
        "no machines.toml migration registered from schema_version {from_version} to {}",
        from_version.saturating_add(1)
    ))
}

fn map_migration_error(err: TomlMigrationError) -> CliError {
    match err {
        TomlMigrationError::Io(host_err) => CliError::Host(host_err),
        other => CliError::Store(other.to_string()),
    }
}
