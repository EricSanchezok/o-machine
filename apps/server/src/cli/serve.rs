// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `oms serve` subcommand: resolves 4-tier config + [`ServerLayout`], installs the
//! unified production logging pipeline (holding [`crate::logging::LogGuard`] through shutdown),
//! boots [`ServerDaemon`], renders the dashboard card & QR banner, and drains on OS signals.

use std::path::PathBuf;

use clap::Args;

use crate::cli::init::{validate_recovery_key_file_path, write_recovery_key_file_0600};
use crate::cli::ui::{
    print_recovery_key_banner, print_recovery_key_file_banner, print_running_footer,
    print_serve_dashboard, print_serve_warnings, print_startup_pairing_banner,
};
use crate::config::{CliConfigOverrides, DaemonConfig, LogFormat, StorageSection};
use crate::env::{
    OMACHINE_CONFIG, OMACHINE_DATA_DIR, OMACHINE_RECOVERY_KEY_FILE, default_data_dir,
};
use crate::error::{Result, ServerError};
use crate::layout::{InstanceLock, ServerLayout};
use crate::logging::init_daemon_logging;
use crate::runtime::{DaemonStartOptions, ServerDaemon, StartupPairingPolicy};

/// CLI arguments for `oms serve`.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct ServeArgs {
    /// Host data directory for `identity/`, `data/`, `logs/`, `workspace/`, and default `config.toml`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Override TCP socket bind address (e.g. `"0.0.0.0:8080"`).
    #[arg(long)]
    pub bind: Option<String>,
    /// Override `[storage]` backend (`sqlite_fs` or `in_memory`).
    #[arg(long)]
    pub storage: Option<String>,
    /// Override `[workspace].dir`.
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Override `[logging].format` (`pretty`, `compact`, or `json`).
    #[arg(long)]
    pub log_format: Option<String>,
    /// Enable rolling file logs under `<data-dir>/logs/` for this run.
    #[arg(long, conflicts_with = "no_log_file")]
    pub log_file: bool,
    /// Disable rolling file logs for this run (overrides `config.toml` and env).
    #[arg(long, conflicts_with = "log_file")]
    pub no_log_file: bool,
    /// Always mint and print a single-use peer pairing QR code on startup.
    #[arg(long, conflicts_with = "no_pair")]
    pub pair: bool,
    /// Suppress automatic startup pairing QR code even when zero paired devices exist.
    #[arg(long, conflicts_with = "pair")]
    pub no_pair: bool,
    /// Optional `0600` file path receiving the first-boot Recovery Key instead of stdout.
    #[arg(long, env = OMACHINE_RECOVERY_KEY_FILE)]
    pub recovery_key_file: Option<PathBuf>,
}

pub(super) async fn run_serve(args: ServeArgs) -> Result<()> {
    let storage = args
        .storage
        .as_deref()
        .map(StorageSection::from_backend_name)
        .transpose()
        .map_err(ServerError::InvalidArgument)?;
    let log_format = args
        .log_format
        .as_deref()
        .map(LogFormat::parse)
        .transpose()
        .map_err(ServerError::InvalidArgument)?;
    let log_file_enabled = if args.log_file {
        Some(true)
    } else if args.no_log_file {
        Some(false)
    } else {
        None
    };

    let default_cfg_path = ServerLayout::new(&args.data_dir).default_config_path();
    let config = DaemonConfig::load_resolved(
        args.config.as_deref(),
        &default_cfg_path,
        &CliConfigOverrides {
            bind: args.bind,
            storage,
            workspace_dir: args.workspace,
            log_format,
            log_file_enabled,
        },
    )?;

    let layout = ServerLayout::from_config(&args.data_dir, &config)?;
    if let Some(rec_path) = args.recovery_key_file.as_deref() {
        validate_recovery_key_file_path(rec_path, &layout)?;
    }
    layout.ensure_directories(config.logging.file.enabled)?;
    let instance_lock = InstanceLock::acquire(&layout.instance_lock_path())?;
    let _log_guard = init_daemon_logging(&config.logging, &layout)?;

    let startup_pairing = if args.pair {
        StartupPairingPolicy::Always
    } else if args.no_pair {
        StartupPairingPolicy::Never
    } else {
        StartupPairingPolicy::AutoIfNoTokens
    };

    let mut daemon = ServerDaemon::start_with_lock(
        DaemonStartOptions {
            data_dir: args.data_dir,
            config: config.clone(),
            startup_pairing,
            oracle_override: None,
        },
        layout.clone(),
        instance_lock,
        args.config.as_deref(),
    )
    .await?;

    print_serve_dashboard(&daemon, &config);
    print_serve_warnings(daemon.preflight());

    if let Some(recovery_key) = daemon.take_generated_recovery_key() {
        if let Some(rec_path) = args.recovery_key_file.as_deref() {
            let written = write_recovery_key_file_0600(rec_path, &layout, &recovery_key)?;
            print_recovery_key_file_banner(&written);
        } else {
            print_recovery_key_banner(&recovery_key);
        }
    }
    if let Some(pairing) = daemon.startup_pairing() {
        print_startup_pairing_banner(pairing);
    }
    print_running_footer();

    daemon.wait_for_shutdown_signal().await
}
