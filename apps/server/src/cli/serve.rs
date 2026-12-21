// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `oms serve` subcommand: resolves 4-tier config + [`ServerLayout`], installs the
//! unified production logging pipeline (holding [`crate::logging::LogGuard`] through shutdown),
//! boots [`ServerDaemon`], renders the dashboard card & QR banner, and drains on OS signals.

use std::path::PathBuf;

use clap::Args;

use crate::cli::init::{deliver_recovery_key_or_fallback, validate_recovery_key_file_path};
use crate::cli::ui::{
    print_running_footer, print_serve_dashboard, print_serve_warnings, print_startup_pairing_banner,
};
use crate::config::{
    CliConfigOverrides, DaemonConfig, ExternalExtensionEntry, LogFormat, StorageSection,
};
use crate::env::{
    OMACHINE_CONFIG, OMACHINE_DATA_DIR, OMACHINE_RECOVERY_KEY_FILE, default_data_dir,
};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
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
    /// Enable host-managed `oms-ext-ops` self-administration for this run.
    #[arg(long, conflicts_with = "no_self_ops")]
    pub self_ops: bool,
    /// Disable host-managed `oms-ext-ops` self-administration for this run.
    #[arg(long, conflicts_with = "self_ops")]
    pub no_self_ops: bool,
    /// Optional `0600` file path receiving the first-boot Recovery Key instead of stdout.
    #[arg(long, env = OMACHINE_RECOVERY_KEY_FILE)]
    pub recovery_key_file: Option<PathBuf>,
    /// Pre-shared least-privilege external extension binding (`<manifest_path>=<token_path>`, repeatable; e.g. `/etc/o-machine/manifests/workspace.toml=/run/secrets/workspace_token`).
    #[arg(long = "external-extension", value_name = "MANIFEST_PATH=TOKEN_PATH")]
    pub external_extensions: Vec<String>,
}

/// Parses a `--external-extension <manifest_path>=<token_path>` CLI flag into [`ExternalExtensionEntry`].
pub fn parse_external_extension_arg(raw: &str) -> Result<ExternalExtensionEntry> {
    let Some((raw_manifest, raw_token)) = raw.split_once('=') else {
        return Err(ServerError::InvalidArgument(format!(
            "invalid --external-extension '{raw}' (expected '<manifest_path>=<token_path>')"
        )));
    };
    let manifest_path = raw_manifest.trim();
    let token_path = raw_token.trim();
    if manifest_path.is_empty() || token_path.is_empty() {
        return Err(ServerError::InvalidArgument(format!(
            "invalid --external-extension '{raw}' (both manifest_path and token_path must be non-empty)"
        )));
    }
    Ok(ExternalExtensionEntry {
        manifest_file: Some(PathBuf::from(manifest_path)),
        extension_id: None,
        permissions: None,
        token_file: PathBuf::from(token_path),
        label: Some("cli-external-extension".to_owned()),
    })
}

fn resolve_serve_config(args: &ServeArgs) -> Result<DaemonConfig> {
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
    let self_ops_enabled = if args.self_ops {
        Some(true)
    } else if args.no_self_ops {
        Some(false)
    } else {
        None
    };

    let external_extensions: Vec<ExternalExtensionEntry> = args
        .external_extensions
        .iter()
        .map(|raw| parse_external_extension_arg(raw))
        .collect::<Result<Vec<_>>>()?;

    let default_cfg_path = ServerLayout::new(&args.data_dir).default_config_path();
    DaemonConfig::load_resolved(
        args.config.as_deref(),
        &default_cfg_path,
        &CliConfigOverrides {
            bind: args.bind.clone(),
            storage,
            workspace_dir: args.workspace.clone(),
            log_format,
            log_file_enabled,
            self_ops_enabled,
            external_extensions,
        },
    )
}

pub(super) async fn run_serve(args: ServeArgs) -> Result<()> {
    let config = resolve_serve_config(&args)?;
    let layout = ServerLayout::from_config(&args.data_dir, &config)?;
    let keystore_initialized = Keystore::from_layout(&layout).is_initialized();
    if let Some(rec_path) = args.recovery_key_file.as_deref()
        && !keystore_initialized
    {
        validate_recovery_key_file_path(rec_path, &layout)?;
    }
    layout.ensure_directories(config.logging.file.enabled)?;
    let instance_lock = InstanceLock::acquire(&layout.instance_lock_path())?;
    let _log_guard = init_daemon_logging(&config.logging, &layout)?;
    if keystore_initialized
        && let Some(rec_path) = args.recovery_key_file.as_deref()
        && rec_path.exists()
    {
        tracing::warn!(
            path = %rec_path.display(),
            "identity keystore is already initialized, but --recovery-key-file still exists on disk; retrieve it safely, delete the handoff file, and remove --recovery-key-file / OMACHINE_RECOVERY_KEY_FILE"
        );
    }

    let startup_pairing = if args.pair {
        StartupPairingPolicy::Always
    } else if args.no_pair {
        StartupPairingPolicy::Never
    } else {
        StartupPairingPolicy::AutoIfNoTokens
    };

    let started = ServerDaemon::start_with_lock(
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
    .await;
    let mut daemon = match started {
        Err(ServerError::FirstBoot {
            source,
            recovery_key,
        }) => {
            // Delivery must not depend on the success of storage, recovery, or extension startup.
            deliver_recovery_key_or_fallback(
                args.recovery_key_file.as_deref(),
                &layout,
                &recovery_key,
            )?;
            return Err(*source);
        }
        other => other?,
    };

    if let Some(recovery_key) = daemon.take_generated_recovery_key() {
        deliver_recovery_key_or_fallback(
            args.recovery_key_file.as_deref(),
            &layout,
            &recovery_key,
        )?;
    }
    print_serve_dashboard(&daemon, &config);
    print_serve_warnings(daemon.preflight());
    if let Some(pairing) = daemon.startup_pairing() {
        print_startup_pairing_banner(pairing);
    }
    print_running_footer();

    serve_until_shutdown(daemon).await
}

async fn serve_until_shutdown(mut daemon: ServerDaemon) -> Result<()> {
    let shutdown = host::process::wait_os_shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            update = daemon.next_startup_pairing() => match update {
                Ok(Some(pairing)) => print_startup_pairing_banner(pairing),
                outcome => {
                    if let Err(err) = outcome {
                        tracing::warn!(error = %err, "failed to refresh startup pairing routes");
                    }
                    shutdown.await;
                    break;
                }
            }
        }
    }
    daemon.shutdown().await
}
