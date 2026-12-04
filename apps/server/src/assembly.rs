// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure dependency wiring (`StorageBundle`, `OracleRouter`) and startup preflight diagnostics
//! separated cleanly from process lifecycle management in [`crate::runtime`].

use std::sync::Arc;

use kernel::Clock;
use oracle::{ModelCatalog, OracleConfig, OracleRouter};
use storage::{SqliteFsConfig, StorageBundle};

use crate::config::{DaemonConfig, StorageSection};
use crate::env::SecretEnvOverlay;
use crate::error::Result;
use crate::layout::ServerLayout;

/// Startup diagnostic report produced during component assembly or `oms config validate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightReport {
    /// Active persistence backend identifier (e.g. `"in_memory"`).
    pub storage_backend: &'static str,
    /// Whether runtime state (events, bots, tokens, pairings, blobs) resets on restart.
    pub storage_volatile: bool,
    /// Number of resolved LLM providers currently available.
    pub configured_providers: usize,
    /// Number of named route aliases declared in `[oracle.routes]`.
    pub route_aliases: usize,
    /// Non-fatal operator advisories surfaced at startup or validation time.
    pub warnings: Vec<String>,
}

/// Assembled `OracleRouter` paired with its resolved [`PreflightReport`].
pub struct AssembledOracle {
    /// Ready-to-run multi-vendor LLM router.
    pub router: Arc<OracleRouter>,
    /// Startup diagnostic report reflecting resolved providers, routes, and storage durability.
    pub preflight: PreflightReport,
}

/// Assembles the concrete [`StorageBundle`] selected by `[storage]` in `config.toml`.
pub async fn assemble_storage(
    section: &StorageSection,
    layout: &ServerLayout,
    clock: Arc<dyn Clock>,
) -> Result<StorageBundle> {
    match section {
        StorageSection::SqliteFs {
            sync,
            read_pool_size,
        } => {
            let cfg = SqliteFsConfig {
                db_path: layout.sqlite_db_path(),
                blobs_dir: layout.blobs_dir(),
                backup_dir: Some(layout.backups_dir().to_path_buf()),
                sync_mode: sync.to_storage_sync_mode(),
                read_pool_size: *read_pool_size,
            };
            Ok(StorageBundle::sqlite_fs_with_clock(cfg, clock).await?)
        }
        StorageSection::InMemory {} => Ok(StorageBundle::in_memory_with_clock(clock)),
    }
}

/// Builds the live [`OracleRouter`] from `config` and the host's single-track credential overlay
/// (`<data-dir>/secrets.env > ambient Process Env`), returning both router and [`PreflightReport`].
pub fn assemble_oracle(config: &DaemonConfig, layout: &ServerLayout) -> Result<AssembledOracle> {
    let secrets = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    assemble_oracle_with_overlay(config, &secrets)
}

/// Builds the live [`OracleRouter`] from `config` and an explicit [`SecretEnvOverlay`]
/// (also used by onboarding connectivity probes before any files are written to disk).
pub fn assemble_oracle_with_overlay(
    config: &DaemonConfig,
    secrets: &SecretEnvOverlay,
) -> Result<AssembledOracle> {
    let catalog = ModelCatalog::builtin();
    let oracle_cfg = config.to_oracle_config_with_env(&catalog, |key| secrets.get(key))?;
    let preflight = build_preflight_report(config, &oracle_cfg);
    let router = Arc::new(OracleRouter::with_catalog(oracle_cfg, catalog)?);
    Ok(AssembledOracle { router, preflight })
}

/// Runs startup preflight diagnostics against `config` and the host's `secrets.env > Process Env`
/// credential overlay without opening sockets or mutating disk.
pub fn run_preflight(config: &DaemonConfig, layout: &ServerLayout) -> Result<PreflightReport> {
    let secrets = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    run_preflight_with_env(config, |key| secrets.get(key))
}

/// Pure testable preflight helper accepting an injectable environment lookup closure.
pub fn run_preflight_with_env(
    config: &DaemonConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<PreflightReport> {
    let catalog = ModelCatalog::builtin();
    let oracle_cfg = config.to_oracle_config_with_env(&catalog, lookup)?;
    Ok(build_preflight_report(config, &oracle_cfg))
}

/// Builds a [`PreflightReport`] when an explicit custom `Oracle` override is injected (e.g. tests).
#[must_use]
pub fn preflight_for_custom_oracle(config: &DaemonConfig) -> PreflightReport {
    let mut warnings = Vec::new();
    if config.storage.is_volatile() {
        warnings.push(volatile_storage_warning(config.storage.backend_name()));
    }
    PreflightReport {
        storage_backend: config.storage.backend_name(),
        storage_volatile: config.storage.is_volatile(),
        configured_providers: 1,
        route_aliases: config.oracle.routes.len(),
        warnings,
    }
}

fn build_preflight_report(config: &DaemonConfig, oracle_cfg: &OracleConfig) -> PreflightReport {
    let mut warnings = Vec::new();
    if config.storage.is_volatile() {
        warnings.push(volatile_storage_warning(config.storage.backend_name()));
    }
    if oracle_cfg.providers.is_empty() {
        warnings.push(
            "no LLM providers are currently configured; set provider API key env vars \
             (e.g. OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY), run `oms init`, \
             or declare [oracle.providers] in config.toml"
                .to_owned(),
        );
    }
    if let Some((provider_id, _)) = config.kernel.default_model.trim().split_once('/')
        && !config
            .oracle
            .routes
            .contains_key(config.kernel.default_model.trim())
        && !oracle_cfg.providers.contains_key(provider_id)
    {
        warnings.push(format!(
            "kernel.default_model '{}' references provider '{}' which is not currently configured \
             (export its API key or save it in secrets.env)",
            config.kernel.default_model, provider_id
        ));
    }
    for (alias, targets) in &config.oracle.routes {
        for target in targets {
            if !oracle_cfg.providers.contains_key(&target.provider) {
                warnings.push(format!(
                    "oracle route '{alias}' references provider '{}' which is not currently configured",
                    target.provider
                ));
            }
        }
    }
    PreflightReport {
        storage_backend: config.storage.backend_name(),
        storage_volatile: config.storage.is_volatile(),
        configured_providers: oracle_cfg.providers.len(),
        route_aliases: oracle_cfg.routes.len(),
        warnings,
    }
}

fn volatile_storage_warning(backend: &str) -> String {
    format!(
        "storage backend '{backend}' is volatile: events, bots, tokens, pairings, and blobs \
         reset on restart (identity keystore and config.toml persist on disk)"
    )
}
