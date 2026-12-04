// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-level server migration orchestrator executed under the exclusive `oms.lock` before
//! opening persistent storage.
//!
//! Ownership split:
//! - Host config & directory layout migrations live here (`apps/server/src/migrate/`).
//! - SQLite O(1) DDL migrations & pre-migration hot backups live in `storage::sqlite::migrations`.
//! - SQLite O(N) resumable data backfills live in `storage::sqlite::background`.
//! - Domain JSON payload upcasting lives alongside type definitions in `proto::compat` / `kernel`.

pub mod config;

use std::path::Path;

use tracing::info;

use crate::error::Result;
use crate::layout::ServerLayout;
use crate::migrate::config::{ConfigMigrationOutcome, migrate_config_file_if_needed};

/// Summary of host-level migrations performed during daemon startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerMigrationReport {
    /// Outcome of checking/migrating the active `config.toml` file.
    pub config: ConfigMigrationOutcome,
}

/// Executes host-level forward migrations against `layout` (and `explicit_config_path` when
/// `--config` was supplied) after [`crate::layout::InstanceLock`] has been acquired and before
/// storage backends are opened.
pub fn prepare_server_data_dir(
    layout: &ServerLayout,
    explicit_config_path: Option<&Path>,
) -> Result<ServerMigrationReport> {
    let default_path = layout.default_config_path();
    let config_path = explicit_config_path.unwrap_or(default_path.as_path());
    let config_outcome = migrate_config_file_if_needed(config_path, layout.backups_dir())?;
    if let ConfigMigrationOutcome::Upgraded {
        from,
        to,
        ref backup_path,
    } = config_outcome
    {
        info!(
            from_version = from,
            to_version = to,
            config = %config_path.display(),
            backup = %backup_path.display(),
            "upgraded server config.toml schema"
        );
    }
    Ok(ServerMigrationReport {
        config: config_outcome,
    })
}
