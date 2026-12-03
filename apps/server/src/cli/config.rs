// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server config { validate | show }` operator inspection subcommands.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::assembly::run_preflight;
use crate::cli::default_data_dir;
use crate::cli::ui::print_preflight_warnings;
use crate::config::{CONFIG_FILE_NAME, CliConfigOverrides, DaemonConfig};
use crate::error::Result;

/// Subcommands under `o-machine-server config`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Load, merge (`OMACHINE_*` env), and validate `config.toml` plus startup preflight checks.
    Validate(ConfigPathArgs),
    /// Print the effective resolved configuration with all literal secrets redacted.
    Show(ConfigShowArgs),
}

/// Shared path selectors for `config` subcommands.
#[derive(Debug, Args)]
pub struct ConfigPathArgs {
    /// Host data directory containing default `config.toml`.
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = "OMACHINE_CONFIG")]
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
    #[arg(long, env = "OMACHINE_DATA_DIR", default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = "OMACHINE_CONFIG")]
    pub config: Option<PathBuf>,
    /// Output format (`toml` or `json`).
    #[arg(long, value_enum, default_value_t = ConfigOutputFormat::Toml)]
    pub format: ConfigOutputFormat,
}

pub(super) fn run_config(cmd: ConfigCommand) -> Result<()> {
    match cmd {
        ConfigCommand::Validate(args) => {
            let default_path = args.data_dir.join(CONFIG_FILE_NAME);
            let cfg = DaemonConfig::load_resolved(
                args.config.as_deref(),
                &default_path,
                &CliConfigOverrides::default(),
            )?;
            let report = run_preflight(&cfg)?;
            println!(
                "Configuration is valid (schema_version={}, bind={}, storage={}, providers={}, routes={}).",
                cfg.schema_version,
                cfg.server.bind,
                report.storage_backend,
                report.configured_providers,
                report.route_aliases
            );
            print_preflight_warnings(&report);
            Ok(())
        }
        ConfigCommand::Show(args) => {
            let default_path = args.data_dir.join(CONFIG_FILE_NAME);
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
    }
}
