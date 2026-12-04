// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server config { validate | show | env | probe }` operator inspection and
//! connectivity verification subcommands.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use oracle::{DEFAULT_PROBE_TIMEOUT, ModelCatalog};

use crate::assembly::{assemble_oracle, run_preflight};
use crate::cli::theme::{
    ColorMode, muted, render_env_table, render_header, render_provider_env_table,
};
use crate::cli::ui::{
    is_interactive_tty, print_preflight_warnings, print_probe_card, print_validation_card,
};
use crate::config::{CliConfigOverrides, DaemonConfig};
use crate::env::{
    OMACHINE_CONFIG, OMACHINE_DATA_DIR, SecretEnvOverlay, default_data_dir, env_status_snapshot,
};
use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;

/// Subcommands under `o-machine-server config`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Load, merge (`OMACHINE_*` / `RUST_LOG` env), and validate `config.toml`, `secrets.env`, layout isolation, and preflight checks.
    Validate(ConfigPathArgs),
    /// Print the effective resolved configuration with all literal secrets redacted.
    Show(ConfigShowArgs),
    /// Print the authoritative registry of runtime env vars and single-track provider credentials (`Process Env > secrets.env`).
    Env(ConfigEnvArgs),
    /// Send a minimal live streaming probe to verify upstream provider credentials and model routing.
    Probe(ConfigProbeArgs),
}

/// Shared path selectors for `config validate`.
#[derive(Debug, Args)]
pub struct ConfigPathArgs {
    /// Host data directory containing default `config.toml` and optional `0600 secrets.env`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
}

/// CLI arguments for `o-machine-server config env`.
#[derive(Debug, Args)]
pub struct ConfigEnvArgs {
    /// Host data directory used to inspect optional `0600 secrets.env` alongside process env vars.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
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

/// CLI arguments for `o-machine-server config probe`.
#[derive(Debug, Args)]
pub struct ConfigProbeArgs {
    /// Host data directory containing `config.toml` and optional `0600 secrets.env`.
    #[arg(long, env = OMACHINE_DATA_DIR, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,
    /// Explicit path to `config.toml` (defaults to `<data-dir>/config.toml`).
    #[arg(long, env = OMACHINE_CONFIG)]
    pub config: Option<PathBuf>,
    /// Model route alias or `<provider>/<model>` to probe (defaults to resolved `kernel.default_model`).
    #[arg(long)]
    pub model: Option<String>,
    /// End-to-end probe timeout in seconds.
    #[arg(long, default_value_t = DEFAULT_PROBE_TIMEOUT.as_secs())]
    pub timeout_secs: u64,
}

pub(super) async fn run_config(cmd: ConfigCommand) -> Result<()> {
    match cmd {
        ConfigCommand::Validate(args) => {
            let default_path = ServerLayout::new(&args.data_dir).default_config_path();
            let cfg = DaemonConfig::load_resolved(
                args.config.as_deref(),
                &default_path,
                &CliConfigOverrides::default(),
            )?;
            let layout = ServerLayout::from_config(&args.data_dir, &cfg)?;
            let report = run_preflight(&cfg, &layout)?;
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
        ConfigCommand::Env(args) => run_config_env(&args),
        ConfigCommand::Probe(args) => run_config_probe(&args).await,
    }
}

fn run_config_env(args: &ConfigEnvArgs) -> Result<()> {
    let mode = ColorMode::detect();
    let snapshot = env_status_snapshot();
    println!("{}", render_header("Environment Variables Registry", mode));
    println!("{}", render_env_table(&snapshot, mode));

    let layout = ServerLayout::new(&args.data_dir);
    let secrets = SecretEnvOverlay::load(&layout.secrets_env_path())?;
    let provider_statuses = secrets.provider_statuses(&ModelCatalog::builtin());
    println!(
        "\n{}",
        render_header(
            "Provider Credentials (Process Env > 0600 secrets.env)",
            mode
        )
    );
    if provider_statuses.is_empty() {
        println!(
            "{}",
            muted(
                "No LLM provider API keys detected in process environment or secrets.env.",
                mode
            )
        );
    } else {
        println!("{}", render_provider_env_table(&provider_statuses, mode));
    }
    Ok(())
}

async fn run_config_probe(args: &ConfigProbeArgs) -> Result<()> {
    if args.timeout_secs == 0 {
        return Err(ServerError::InvalidArgument(
            "--timeout-secs must be >= 1".to_owned(),
        ));
    }
    let default_path = ServerLayout::new(&args.data_dir).default_config_path();
    let cfg = DaemonConfig::load_resolved(
        args.config.as_deref(),
        &default_path,
        &CliConfigOverrides::default(),
    )?;
    let layout = ServerLayout::from_config(&args.data_dir, &cfg)?;
    let target_model = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(cfg.kernel.default_model.as_str())
        .to_owned();

    let assembled = assemble_oracle(&cfg, &layout)?;
    let spinner = if is_interactive_tty() {
        let pb = ProgressBar::new_spinner();
        let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner())
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]);
        pb.set_style(style);
        pb.enable_steady_tick(Duration::from_millis(80));
        pb.set_message(format!("Probing {target_model}..."));
        Some(pb)
    } else {
        None
    };

    let res = assembled
        .router
        .probe_model(&target_model, Duration::from_secs(args.timeout_secs))
        .await;
    if let Some(pb) = spinner {
        pb.finish_and_clear();
    }

    let report = res?;
    print_probe_card(&report);
    Ok(())
}
