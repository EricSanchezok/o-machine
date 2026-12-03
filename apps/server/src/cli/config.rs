// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server config { validate | show | env }` operator inspection subcommands.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::assembly::run_preflight;
use crate::cli::theme::{ColorMode, render_env_table, render_header};
use crate::cli::ui::{print_preflight_warnings, print_validation_card};
use crate::config::{CliConfigOverrides, DaemonConfig};
use crate::env::{OMACHINE_CONFIG, OMACHINE_DATA_DIR, default_data_dir, env_status_snapshot};
use crate::error::Result;
use crate::layout::ServerLayout;

/// Subcommands under `o-machine-server config`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Load, merge (`OMACHINE_*` / `RUST_LOG` env), and validate `config.toml`, layout isolation, and preflight checks.
    Validate(ConfigPathArgs),
    /// Print the effective resolved configuration with all literal secrets redacted.
    Show(ConfigShowArgs),
    /// Print the authoritative registry of all supported environment variables and their live status.
    Env,
}

/// Shared path selectors for `config` subcommands.
#[derive(Debug, Args)]
pub struct ConfigPathArgs {
    /// Host data directory containing default `config.toml`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
}

/// Output format for `o-machine-server config show`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConfigOutputFormat {
    /// Pretty-printed TOML (default).
    #[default]
    Toml,
    /// Pretty-printed JSON.
    Json,
}

/// CLI arguments for `o-machine-server config show`.
#[derive(Debug, Args)]
pub struct ConfigShowArgs {
    /// Host data directory containing default `config.toml`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Output format (`toml` or `json`).
    #[arg(long, value_enum, default_value_t = ConfigOutputFormat::Toml)]
    pub format: ConfigOutputFormat,
}

pub(super) fn run_config(cmd: ConfigCommand) -> Result<()> {
    match cmd {
        ConfigCommand::Validate(args) => {
            let default_path = ServerLayout::new(&args.data_dir).default_config_path();
            let cfg = DaemonConfig::load_resolved(
                args.config.as_deref(),
                &default_path,
                &CliConfigOverrides::default(),
            )?;
            let layout = ServerLayout::from_config(&args.data_dir, &cfg)?;
            let report = run_preflight(&cfg)?;
            print_validation_card(&cfg, &layout, &report);
            print_preflight_warnings(&report);
            Ok(())
        }
        ConfigCommand::Show(args) => {
            let default_path = ServerLayout::new(&args.data_dir).default_config_path();
            let cfg = DaemonConfig::load_resolved(
                args.config.as_deref(),
                &default_path,
                &CliConfigOverrides::default(),
            )?;
            let rendered = match args.format {
                ConfigOutputFormat::Toml => cfg.render_redacted_toml()?,
                ConfigOutputFormat::Json => cfg.render_redacted_json()?,
            };
            println!("{rendered}");
            Ok(())
        }
        ConfigCommand::Env => {
            let mode = ColorMode::detect();
            let snapshot = env_status_snapshot();
            println!("{}", render_header("Environment Variables Registry", mode));
            println!("{}", render_env_table(&snapshot, mode));
            Ok(())
        }
    }
}
