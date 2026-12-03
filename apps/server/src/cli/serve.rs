// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server serve` subcommand: resolves 4-tier config, starts [`ServerDaemon`], prints
//! preflight notices and optional one-time onboarding banners, and drains cleanly on OS signals.

use std::path::PathBuf;

use clap::Args;

use crate::cli::default_data_dir;
use crate::cli::ui::{
    print_bootstrap_pairing_banner, print_preflight_warnings, print_recovery_key_banner,
};
use crate::config::{CONFIG_FILE_NAME, CliConfigOverrides, DaemonConfig, StorageSection};
use crate::error::{Result, ServerError};
use crate::runtime::{BootstrapPairingPolicy, DaemonStartOptions, ServerDaemon};

/// CLI arguments for `o-machine-server serve`.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Host data directory for keystore and default `config.toml`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = "OMACHINE_CONFIG")]
    pub config: Option<PathBuf>,
    /// Override TCP socket bind address (e.g. `"0.0.0.0:8080"`).
    #[arg(long)]
    pub bind: Option<String>,
    /// Override `[storage]` backend (currently available: `in_memory`).
    #[arg(long)]
    pub storage: Option<String>,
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
    let default_cfg_path = args.data_dir.join(CONFIG_FILE_NAME);
    let config = DaemonConfig::load_resolved(
        args.config.as_deref(),
        &default_cfg_path,
        &CliConfigOverrides {
            bind: args.bind,
            storage,
        },
    )?;

    let bootstrap_pairing = if args.bootstrap_pair {
        BootstrapPairingPolicy::Always
    } else if args.no_bootstrap_pair {
        BootstrapPairingPolicy::Never
    } else {
        BootstrapPairingPolicy::AutoIfNoTokens
    };

    let mut daemon = ServerDaemon::start(DaemonStartOptions {
        data_dir: args.data_dir,
        config,
        bootstrap_pairing,
        oracle_override: None,
    })
    .await?;

    println!("O-Machine Server listening on {}", daemon.local_http_url());
    println!("MachineId: {}", daemon.machine_id());
    println!(
        "Storage: {} | Providers: {} | Routes: {}",
        daemon.preflight().storage_backend,
        daemon.preflight().configured_providers,
        daemon.preflight().route_aliases
    );
    print_preflight_warnings(daemon.preflight());

    if let Some(recovery_key) = daemon.take_generated_recovery_key() {
        print_recovery_key_banner(&recovery_key);
    }
    if let Some(bootstrap) = daemon.bootstrap_pairing() {
        print_bootstrap_pairing_banner(bootstrap);
    }

    daemon.wait_for_shutdown_signal().await
}
