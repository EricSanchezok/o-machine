// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server init` subcommand with clean separation between non-interactive automation
//! (`flags` / `config.toml`) and the reserved interactive SSH onboarding wizard seam.

use std::path::PathBuf;

use clap::Args;
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use proto::MachineId;

use crate::cli::default_data_dir;
use crate::cli::ui::print_recovery_key_banner;
use crate::config::{CONFIG_FILE_NAME, DaemonConfig, StorageSection};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;

/// Execution mode for `o-machine-server init`, preserving clean coexistence between headless
/// automation (Docker / systemd / CI) and future interactive SSH setup wizards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingMode {
    /// Deterministic flag/default execution with zero terminal prompts.
    NonInteractive,
    /// Interactive terminal wizard populating [`InitParams`] before calling [`execute_init`].
    Interactive,
}

/// CLI arguments for `o-machine-server init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Host data directory for keystore and starter `config.toml`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Optional explicit output path for starter `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = "OMACHINE_CONFIG")]
    pub config: Option<PathBuf>,
    /// TCP bind address written into starter `config.toml`.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub bind: String,
    /// Persistence backend written into `[storage]` (currently available: `in_memory`).
    #[arg(long, default_value = "in_memory")]
    pub storage: String,
    /// Initial primary model alias/ID written into `[kernel].default_model`.
    #[arg(long, default_value = "default")]
    pub default_model: String,
    /// Optional human-readable display name stored in `identity_profile.json`.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional human-readable handle or domain alias stored in `identity_profile.json`.
    #[arg(long)]
    pub handle: Option<String>,
    /// Advertised HTTP(S) endpoints stored in `identity_profile.json` and starter `config.toml`.
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,
    /// Run strictly non-interactively using flags and defaults (suitable for Docker/systemd/CI).
    #[arg(long, conflicts_with = "interactive")]
    pub non_interactive: bool,
    /// Launch the interactive SSH onboarding wizard (seam reserved for a future release).
    #[arg(long, conflicts_with = "non_interactive")]
    pub interactive: bool,
    /// Overwrite an existing identity keystore and starter `config.toml` if present.
    #[arg(long)]
    pub force: bool,
}

/// Pure, UI-agnostic initialization parameters shared by both non-interactive flags and future
/// interactive onboarding wizards.
#[derive(Debug, Clone)]
pub struct InitParams {
    /// Host data directory for `0600 signing.key`, `identity_log.json`, and `identity_profile.json`.
    pub data_dir: PathBuf,
    /// Output path for starter `config.toml`.
    pub config_path: PathBuf,
    /// TCP bind address.
    pub bind: String,
    /// Persistence backend selection.
    pub storage: StorageSection,
    /// Initial `[kernel].default_model`.
    pub default_model: String,
    /// Initial display name in `identity_profile.json`.
    pub display_name: Option<String>,
    /// Initial handle/alias in `identity_profile.json`.
    pub handle: Option<String>,
    /// Initial advertised HTTP(S) endpoints.
    pub endpoints: Vec<String>,
    /// Overwrite existing keystore and `config.toml` when `true`.
    pub force: bool,
}

/// Result returned by [`execute_init`].
#[derive(Debug)]
pub struct InitResult {
    /// Newly generated immutable cryptographic [`MachineId`].
    pub machine_id: MachineId,
    /// Path to starter `config.toml`.
    pub config_path: PathBuf,
    /// `true` if `config.toml` was written/overwritten, `false` if preserved untouched.
    pub config_written: bool,
    /// One-time offline cold [`RecoveryKey`] (never persisted to server disk).
    pub recovery_key: RecoveryKey,
}

/// Validates parameters, initializes the `0600` [`Keystore`], and atomically writes starter `config.toml`.
pub fn execute_init(params: InitParams, now_ms: i64) -> Result<InitResult> {
    let mut starter = DaemonConfig::default();
    starter.server.bind = params.bind;
    starter
        .server
        .advertised_endpoints
        .clone_from(&params.endpoints);
    starter.storage = params.storage;
    starter.kernel.default_model = params.default_model;
    starter.validate()?;

    let keystore = Keystore::new(&params.data_dir);
    let (loaded, recovery_key) = keystore.init(
        now_ms,
        params.display_name,
        params.handle,
        params.endpoints,
        params.force,
    )?;

    let config_written = starter.write_starter_atomic(&params.config_path, params.force)?;
    Ok(InitResult {
        machine_id: loaded.log.machine_id,
        config_path: params.config_path,
        config_written,
        recovery_key,
    })
}

pub(super) fn run_init(args: InitArgs) -> Result<()> {
    let mode = if args.interactive {
        OnboardingMode::Interactive
    } else {
        OnboardingMode::NonInteractive
    };
    if mode == OnboardingMode::Interactive {
        return Err(ServerError::InvalidArgument(
            "interactive onboarding wizard is not implemented yet; pass flags (or --non-interactive) \
             to initialize via CLI/TOML"
                .to_owned(),
        ));
    }

    let storage =
        StorageSection::from_backend_name(&args.storage).map_err(ServerError::InvalidArgument)?;
    let config_path = args
        .config
        .unwrap_or_else(|| args.data_dir.join(CONFIG_FILE_NAME));
    let params = InitParams {
        data_dir: args.data_dir.clone(),
        config_path,
        bind: args.bind,
        storage,
        default_model: args.default_model,
        display_name: args.name,
        handle: args.handle,
        endpoints: args.endpoints,
        force: args.force,
    };

    let result = execute_init(params, SystemClock::new().now_ms())?;
    println!(
        "Initialized O-Machine server at {}",
        args.data_dir.display()
    );
    println!("MachineId: {}", result.machine_id);
    if result.config_written {
        println!("Config: {} (written)", result.config_path.display());
    } else {
        println!(
            "Config: {} (existing file preserved)",
            result.config_path.display()
        );
    }
    print_recovery_key_banner(&result.recovery_key);
    Ok(())
}
