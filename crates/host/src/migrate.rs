// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared versioned TOML configuration pre-flight inspector and forward migration pipeline used
//! symmetrically by `oms` (`config.toml`) and `om` (`machines.toml`).
//!
//! Runs *before* strict `#[serde(deny_unknown_fields)]` deserialization so:
//! - Missing `schema_version` defaults cleanly to [`INITIAL_TOML_SCHEMA_VERSION`] (`1`), never
//!   the binary's latest version (ensuring future `v1 -> v2` migrations never skip implicit-v1 files).
//! - Newer-than-supported files fail fast with an actionable upgrade error rather than a raw
//!   unknown-field parse failure.
//! - Older files advance step-by-step, preserve a `.v<from>.bak` snapshot, and rewrite atomically.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::error::HostError;
use crate::fs::{ensure_secure_dir, write_bytes_atomic};

/// Baseline schema version assumed when a versioned TOML file omits `schema_version`.
pub const INITIAL_TOML_SCHEMA_VERSION: u32 = 1;

/// Static metadata identifying one versioned TOML configuration file family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TomlSchemaSpec<'a> {
    /// Human-readable file name for diagnostics (e.g. `"config.toml"` or `"machines.toml"`).
    pub file_label: &'a str,
    /// Binary name referenced in upgrade hints (e.g. `"oms"` or `"om"`).
    pub binary_name: &'a str,
    /// Current schema version supported by this binary.
    pub target_version: u32,
}

/// Result of checking or upgrading an on-disk versioned TOML file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TomlMigrationOutcome {
    /// File was absent or already matched `spec.target_version` (left untouched on disk).
    Current,
    /// File was upgraded on disk after preserving a pre-upgrade `.bak` snapshot.
    Upgraded {
        /// Original `schema_version` observed on disk.
        from: u32,
        /// Target `schema_version` written to disk.
        to: u32,
        /// Path to the preserved pre-upgrade copy.
        backup_path: PathBuf,
    },
}

/// In-memory result of inspecting and (when older) upgrading a raw TOML document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedToml {
    /// Original `schema_version` declared in the TOML header (`1` when omitted).
    pub from_version: u32,
    /// Target `schema_version` after any forward transforms.
    pub to_version: u32,
    /// Re-serialized upgraded TOML when `from_version < to_version`; `None` when already current.
    pub upgraded_toml: Option<String>,
}

/// Structured failure returned by [`prepare_versioned_toml`] and [`migrate_versioned_toml_file`].
#[derive(Debug, Error)]
pub enum TomlMigrationError {
    /// Raw TOML failed syntax parsing before version inspection.
    #[error("invalid {file_label} syntax: {message}")]
    Syntax {
        /// Owning TOML file label.
        file_label: String,
        /// Underlying parser error message.
        message: String,
    },
    /// `schema_version` field is invalid (non-integer, `0`, or out of `u32` range).
    #[error("{0}")]
    InvalidVersion(String),
    /// On-disk file declares a newer `schema_version` than this binary supports.
    #[error(
        "{file_label} schema_version {found} is newer than this {binary_name} binary supports \
         (v{supported}); please upgrade {binary_name}"
    )]
    NewerVersionUnsupported {
        /// Owning TOML file label.
        file_label: String,
        /// Version found in the file.
        found: u32,
        /// Maximum version supported by this binary.
        supported: u32,
        /// Binary name to upgrade.
        binary_name: String,
    },
    /// Step migration callback failed or no step was registered for `from -> to`.
    #[error("{file_label} migration from schema_version {from} to {to} failed: {message}")]
    StepFailed {
        /// Owning TOML file label.
        file_label: String,
        /// Source version.
        from: u32,
        /// Target step version.
        to: u32,
        /// Diagnostic failure detail.
        message: String,
    },
    /// Re-serializing the migrated TOML table failed.
    #[error("serialize migrated {file_label} failed: {message}")]
    Serialize {
        /// Owning TOML file label.
        file_label: String,
        /// Serializer diagnostic message.
        message: String,
    },
    /// Underlying filesystem I/O failure during read, backup, or atomic rewrite.
    #[error(transparent)]
    Io(#[from] HostError),
}

/// Inspects `schema_version` in `raw` before strict deserialization, rejecting `0` or newer
/// versions cleanly and applying `step_fn(current_version, &mut table)` until `spec.target_version`.
pub fn prepare_versioned_toml<F>(
    raw: &str,
    spec: TomlSchemaSpec<'_>,
    mut step_fn: F,
) -> std::result::Result<PreparedToml, TomlMigrationError>
where
    F: FnMut(u32, &mut toml::Table) -> std::result::Result<(), String>,
{
    let mut table: toml::Table = toml::from_str(raw).map_err(|err| TomlMigrationError::Syntax {
        file_label: spec.file_label.to_owned(),
        message: err.to_string(),
    })?;

    let from_version = extract_schema_version(&table, spec.file_label)?;
    if from_version == 0 {
        return Err(TomlMigrationError::InvalidVersion(format!(
            "{} schema_version 0 is invalid; expected >= 1",
            spec.file_label
        )));
    }
    if from_version > spec.target_version {
        return Err(TomlMigrationError::NewerVersionUnsupported {
            file_label: spec.file_label.to_owned(),
            found: from_version,
            supported: spec.target_version,
            binary_name: spec.binary_name.to_owned(),
        });
    }
    if from_version == spec.target_version {
        return Ok(PreparedToml {
            from_version,
            to_version: spec.target_version,
            upgraded_toml: None,
        });
    }

    let mut current = from_version;
    while current < spec.target_version {
        let next = current.saturating_add(1);
        step_fn(current, &mut table).map_err(|message| TomlMigrationError::StepFailed {
            file_label: spec.file_label.to_owned(),
            from: current,
            to: next,
            message,
        })?;
        current = next;
    }
    table.insert(
        "schema_version".to_owned(),
        toml::Value::Integer(i64::from(spec.target_version)),
    );
    let rendered = toml::to_string_pretty(&table).map_err(|err| TomlMigrationError::Serialize {
        file_label: spec.file_label.to_owned(),
        message: err.to_string(),
    })?;
    Ok(PreparedToml {
        from_version,
        to_version: spec.target_version,
        upgraded_toml: Some(rendered),
    })
}

/// Reads `path` once, validates/migrates its `schema_version`, and (when older) writes a
/// `.v<from>.bak` snapshot and atomically rewrites `path`, returning `(effective_toml, outcome)`.
pub fn load_and_migrate_versioned_toml<F>(
    path: &Path,
    backup_dir: Option<&Path>,
    spec: TomlSchemaSpec<'_>,
    step_fn: F,
) -> std::result::Result<(String, TomlMigrationOutcome), TomlMigrationError>
where
    F: FnMut(u32, &mut toml::Table) -> std::result::Result<(), String>,
{
    let raw = fs::read_to_string(path).map_err(HostError::Io)?;
    let prepared = prepare_versioned_toml(&raw, spec, step_fn)?;
    let Some(upgraded) = prepared.upgraded_toml else {
        return Ok((raw, TomlMigrationOutcome::Current));
    };

    let backup_name = format!("{}.v{}.bak", spec.file_label, prepared.from_version);
    let backup_path = if let Some(dir) = backup_dir {
        ensure_secure_dir(dir)?;
        dir.join(backup_name)
    } else {
        path.with_file_name(backup_name)
    };
    write_bytes_atomic(&backup_path, raw.as_bytes())?;
    write_bytes_atomic(path, upgraded.as_bytes())?;

    Ok((
        upgraded,
        TomlMigrationOutcome::Upgraded {
            from: prepared.from_version,
            to: prepared.to_version,
            backup_path,
        },
    ))
}

/// Checks `path` when present on disk; when an older schema version is detected, writes a
/// `.v<from>.bak` snapshot (inside `backup_dir` when provided, or sibling to `path`) and
/// atomically rewrites `path` with the upgraded TOML.
pub fn migrate_versioned_toml_file<F>(
    path: &Path,
    backup_dir: Option<&Path>,
    spec: TomlSchemaSpec<'_>,
    step_fn: F,
) -> std::result::Result<TomlMigrationOutcome, TomlMigrationError>
where
    F: FnMut(u32, &mut toml::Table) -> std::result::Result<(), String>,
{
    if !path.exists() {
        return Ok(TomlMigrationOutcome::Current);
    }
    let (_, outcome) = load_and_migrate_versioned_toml(path, backup_dir, spec, step_fn)?;
    Ok(outcome)
}

fn extract_schema_version(
    table: &toml::Table,
    file_label: &str,
) -> std::result::Result<u32, TomlMigrationError> {
    let Some(value) = table.get("schema_version") else {
        return Ok(INITIAL_TOML_SCHEMA_VERSION);
    };
    let Some(raw) = value.as_integer() else {
        return Err(TomlMigrationError::InvalidVersion(format!(
            "{file_label} schema_version must be a positive integer"
        )));
    };
    u32::try_from(raw).map_err(|_| {
        TomlMigrationError::InvalidVersion(format!(
            "{file_label} schema_version {raw} is out of valid u32 range"
        ))
    })
}
