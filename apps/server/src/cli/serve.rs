// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server serve` subcommand: resolves 4-tier config + [`ServerLayout`], installs the
//! unified production logging pipeline (holding [`crate::logging::LogGuard`] through shutdown),
//! boots [`ServerDaemon`], renders the dashboard card & QR banner, and drains on OS signals.

use std::path::PathBuf;

use clap::Args;

use crate::cli::ui::{
    print_bootstrap_pairing_banner, print_recovery_key_banner, print_running_footer,
    print_serve_dashboard, print_serve_warnings,
};
use crate::config::{CliConfigOverrides, DaemonConfig, LogFormat, StorageSection};
use crate::env::{OMACHINE_CONFIG, OMACHINE_DATA_DIR, default_data_dir};
use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;
use crate::logging::init_daemon_logging;
use crate::runtime::{BootstrapPairingPolicy, DaemonStartOptions, ServerDaemon};

/// CLI arguments for `o-machine-server serve`.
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
    /// Override `[storage]` backend (currently available: `in_memory`).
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
    /// Always mint and print an initial admin single-use pairing QR code on startup.
    #[arg(long, conflicts_with = "no_bootstrap_pair")]
    pub bootstrap_pair: bool,
    /// Suppress automatic bootstrap pairing QR code even when zero paired tokens exist.
    #[arg(long, conflicts_with = "bootstrap_pair")]
    pub no_bootstrap_pair: bool,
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
    let _log_guard = init_daemon_logging(&config.logging, &layout)?;

    let bootstrap_pairing = if args.bootstrap_pair {
        BootstrapPairingPolicy::Always
    } else if args.no_bootstrap_pair {
        BootstrapPairingPolicy::Never
    } else {
        BootstrapPairingPolicy::AutoIfNoTokens
    };

    let mut daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: args.data_dir,
        config: config.clone(),
        bootstrap_pairing,
        oracle_override: None,
    })
    .await?;

    print_serve_dashboard(&daemon, &config);
    print_serve_warnings(daemon.preflight());

    if let Some(recovery_key) = daemon.take_generated_recovery_key() {
        print_recovery_key_banner(&recovery_key);
    }
    if let Some(bootstrap) = daemon.bootstrap_pairing() {
        print_bootstrap_pairing_banner(bootstrap);
    }
    print_running_footer();

    daemon.wait_for_shutdown_signal().await
}
