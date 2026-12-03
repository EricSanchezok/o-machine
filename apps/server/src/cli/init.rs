// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `o-machine-server init` subcommand unifying deterministic non-interactive automation
//! (`flags` / `config.toml`) and the interactive streaming setup wizard (`cli::wizard`).

use std::path::{Path, PathBuf};

use clap::Args;
use kernel::SystemClock;
use kernel::identity::RecoveryKey;
use proto::MachineId;

use crate::cli::default_data_dir;
use crate::cli::theme::{ColorMode, render_kv_table, success_badge};
use crate::cli::ui::{is_interactive_tty, print_recovery_key_banner};
use crate::cli::wizard::run_interactive_init;
use crate::config::{CONFIG_FILE_NAME, DaemonConfig, LogFormat, StorageSection};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::{ServerLayout, WORKSPACE_DIR_NAME};

/// Execution mode for `o-machine-server init`, preserving clean coexistence between headless
/// automation (Docker / systemd / CI) and interactive SSH onboarding wizards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingMode {
    /// Deterministic flag/default execution with zero terminal prompts.
    NonInteractive,
    /// Interactive `cliclack` streaming wizard populating [`InitParams`] before calling [`execute_init`].
    Interactive,
}

/// CLI arguments for `o-machine-server init`.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct InitArgs {
    /// Host data directory for `identity/`, `data/`, `logs/`, `workspace/`, and starter `config.toml`.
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
    /// Isolated cloud agent workspace path (relative to `<data-dir>` or absolute).
    #[arg(long, default_value = WORKSPACE_DIR_NAME)]
    pub workspace: PathBuf,
    /// Diagnostic log format (`pretty`, `compact`, or `json`).
    #[arg(long, default_value = "pretty")]
    pub log_format: String,
    /// Enable non-blocking daily rolling file logs under `<data-dir>/logs/`.
    #[arg(long)]
    pub log_file: bool,
    /// Initial primary model alias/ID written into `[kernel].default_model`.
    #[arg(long, default_value = "default")]
    pub default_model: String,
    /// Optional human-readable display name stored in `identity/identity_profile.json`.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional human-readable handle or domain alias stored in `identity/identity_profile.json`.
    #[arg(long)]
    pub handle: Option<String>,
    /// Advertised HTTP(S) endpoints stored in `identity/identity_profile.json` and starter `config.toml`.
    #[arg(long = "endpoint")]
    pub endpoints: Vec<String>,
    /// Run strictly non-interactively using flags and defaults (suitable for Docker/systemd/CI).
    #[arg(long, conflicts_with = "interactive")]
    pub non_interactive: bool,
    /// Launch the interactive streaming SSH onboarding wizard.
    #[arg(long, conflicts_with = "non_interactive")]
    pub interactive: bool,
    /// Overwrite an existing identity keystore and starter `config.toml` if present.
    #[arg(long)]
    pub force: bool,
}

impl InitArgs {
    /// Returns `true` when explicit non-default automation flags were passed by the caller.
    #[must_use]
    pub fn has_explicit_automation_flags(&self) -> bool {
        self.name.is_some()
            || self.handle.is_some()
            || !self.endpoints.is_empty()
            || self.force
            || self.log_file
            || self.bind != "127.0.0.1:8080"
            || self.storage != "in_memory"
            || self.workspace != Path::new(WORKSPACE_DIR_NAME)
            || self.log_format != "pretty"
            || self.default_model != "default"
    }
}

/// Pure, UI-agnostic initialization parameters shared by both non-interactive flags and the
/// interactive streaming wizard.
#[derive(Debug, Clone)]
pub struct InitParams {
    /// Host root directory (`~/.o-machine` or `--data-dir`).
    pub data_dir: PathBuf,
    /// Output path for starter `config.toml`.
    pub config_path: PathBuf,
    /// TCP bind address.
    pub bind: String,
    /// Persistence backend selection.
    pub storage: StorageSection,
    /// Sandboxed cloud agent workspace directory.
    pub workspace_dir: PathBuf,
    /// Diagnostic log output format.
    pub log_format: LogFormat,
    /// Whether daily rolling file logs are enabled.
    pub log_file_enabled: bool,
    /// Initial `[kernel].default_model`.
    pub default_model: String,
    /// Initial display name in `identity/identity_profile.json`.
    pub display_name: Option<String>,
    /// Initial handle/alias in `identity/identity_profile.json`.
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
    /// Resolved partitioned [`ServerLayout`].
    pub layout: ServerLayout,
    /// Path to starter `config.toml`.
    pub config_path: PathBuf,
    /// `true` if `config.toml` was written/overwritten, `false` if preserved untouched.
    pub config_written: bool,
    /// One-time offline cold [`RecoveryKey`] (never persisted to server disk).
    pub recovery_key: RecoveryKey,
}

/// Deterministically selects [`OnboardingMode`] from explicit flag preference, automation args, and TTY state.
pub fn resolve_onboarding_mode(
    explicit: Option<OnboardingMode>,
    has_automation_flags: bool,
    is_tty: bool,
) -> Result<OnboardingMode> {
    match explicit {
        Some(OnboardingMode::NonInteractive) => Ok(OnboardingMode::NonInteractive),
        Some(OnboardingMode::Interactive) => {
            if !is_tty {
                return Err(ServerError::InvalidArgument(
                    "--interactive requires an interactive terminal (TTY); pass --non-interactive for scripts/containers"
                        .to_owned(),
                ));
            }
            Ok(OnboardingMode::Interactive)
        }
        None => {
            if is_tty && !has_automation_flags {
                Ok(OnboardingMode::Interactive)
            } else {
                Ok(OnboardingMode::NonInteractive)
            }
        }
    }
}

/// Validates parameters & layout isolation, creates partitioned `0700` directories, initializes
/// the `0600` `identity/` [`Keystore`], and atomically writes starter `config.toml`.
pub fn execute_init(params: InitParams, now_ms: i64) -> Result<InitResult> {
    let mut starter = DaemonConfig::default();
    starter.server.bind = params.bind;
    starter
        .server
        .advertised_endpoints
        .clone_from(&params.endpoints);
    starter.storage = params.storage;
    starter.workspace.dir = params.workspace_dir;
    starter.logging.format = params.log_format;
    starter.logging.file.enabled = params.log_file_enabled;
    starter.kernel.default_model = params.default_model;
    starter.validate()?;

    let layout = ServerLayout::from_config(&params.data_dir, &starter)?;
    layout.ensure_directories(starter.logging.file.enabled)?;

    let keystore = Keystore::from_layout(&layout);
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
        layout,
        config_path: params.config_path,
        config_written,
        recovery_key,
    })
}

pub(super) fn run_init(args: InitArgs) -> Result<()> {
    let explicit = if args.non_interactive {
        Some(OnboardingMode::NonInteractive)
    } else if args.interactive {
        Some(OnboardingMode::Interactive)
    } else {
        None
    };
    let mode = resolve_onboarding_mode(
        explicit,
        args.has_explicit_automation_flags(),
        is_interactive_tty(),
    )?;
    if mode == OnboardingMode::Interactive {
        return run_interactive_init(&args);
    }

    let storage =
        StorageSection::from_backend_name(&args.storage).map_err(ServerError::InvalidArgument)?;
    let log_format = LogFormat::parse(&args.log_format).map_err(ServerError::InvalidArgument)?;
    let config_path = args
        .config
        .unwrap_or_else(|| args.data_dir.join(CONFIG_FILE_NAME));

    let params = InitParams {
        data_dir: args.data_dir,
        config_path,
        bind: args.bind,
        storage,
        workspace_dir: args.workspace,
        log_format,
        log_file_enabled: args.log_file,
        default_model: args.default_model,
        display_name: args.name,
        handle: args.handle,
        endpoints: args.endpoints,
        force: args.force,
    };

    let result = execute_init(params, SystemClock::new().now_ms())?;
    let color = ColorMode::detect();
    let rows = vec![
        ("MachineId", result.machine_id.to_string()),
        (
            "Identity Dir",
            result.layout.identity_dir().display().to_string(),
        ),
        (
            "Workspace Dir",
            result.layout.workspace_dir().display().to_string(),
        ),
        (
            "Config",
            format!(
                "{} ({})",
                result.config_path.display(),
                if result.config_written {
                    "written"
                } else {
                    "preserved"
                }
            ),
        ),
    ];
    println!("{}", success_badge("Initialized O-Machine server.", color));
    println!("{}", render_kv_table(&rows, color));
    print_recovery_key_banner(&result.recovery_key);
    Ok(())
}
