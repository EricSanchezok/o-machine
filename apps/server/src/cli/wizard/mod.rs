// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Streaming interactive SSH onboarding wizard for `oms init` built with
//! `cliclack`, `indicatif`, `owo-colors`, and `comfy-table`.
//!
//! Supports two depths following an "Inference First" onboarding flow:
//! - [`InitFlow::Quickstart`]: Model/credentials + optional display name (3-4 steps, smart defaults).
//! - [`InitFlow::Custom`]: Full step-by-step control over directories, model, identity, network, and logging.

mod model;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gateway::protocol::normalize_direct_endpoint_url;
use host::theme::{ColorMode, accent, render_header, render_kv_borderless, terminal_width};
use indicatif::{ProgressBar, ProgressStyle};
use kernel::SystemClock;

use crate::cli::init::{
    InitArgs, InitFlow, InitParams, execute_init, format_serve_launch_command,
    validate_recovery_key_file_path, write_recovery_key_file_0600,
};
use crate::cli::wizard::model::{ModelSetupOutcome, run_model_setup};
use crate::config::{DaemonConfig, LogFormat, StorageSection};
use crate::env::{SecretEnvOverlay, default_data_dir, detect_color_mode};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::ServerLayout;

/// Launches the interactive streaming setup wizard seeded with `config` (`Default < env < CLI`)
/// and feeds collected answers into [`execute_init`].
pub(super) async fn run_interactive_init(args: &InitArgs, mut config: DaemonConfig) -> Result<()> {
    let mode = detect_color_mode();
    println!();
    cliclack::intro(render_header("Interactive Setup", mode))?;

    let flow = resolve_flow(args.flow)?;
    let (data_dir, display_name, handle, model_outcome) = match flow {
        InitFlow::Quickstart => run_quickstart_prompts(args, &mut config, mode).await?,
        InitFlow::Custom => run_custom_prompts(args, &mut config, mode).await?,
    };

    if let Some((provider_id, entry)) = model_outcome.custom_provider {
        config.oracle.providers.insert(provider_id, entry);
    }
    config.kernel.default_model = model_outcome.default_model;

    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| ServerLayout::new(&data_dir).default_config_path());
    let Some(force) = prompt_overwrite_if_needed(&data_dir, args.force)? else {
        cliclack::outro_cancel("Setup cancelled. Existing identity preserved.")?;
        return Ok(());
    };

    let preview = render_review_table(&WizardReview {
        flow,
        data_dir: &data_dir,
        cfg: &config,
        display_name: display_name.as_deref(),
        handle: handle.as_deref(),
        secret_entries: &model_outcome.secret_entries,
        probe_verified: model_outcome.probe_verified,
        mode,
    });
    cliclack::note("Configuration Summary", preview)?;

    let confirmed = cliclack::confirm("Initialize O-Machine server with these settings?")
        .initial_value(true)
        .interact()?;
    if !confirmed {
        cliclack::outro_cancel("Setup cancelled. No files were written.")?;
        return Ok(());
    }

    let pre_layout = ServerLayout::from_config(&data_dir, &config)?;
    let recovery_key_file = args.resolved_recovery_key_file();
    if let Some(rec_path) = recovery_key_file.as_deref() {
        validate_recovery_key_file_path(rec_path, &pre_layout)?;
    }

    let params = InitParams {
        data_dir: data_dir.clone(),
        config_path,
        config,
        display_name,
        handle,
        secret_entries: model_outcome.secret_entries,
        force,
    };

    let result = run_provision_with_spinner(params)?;
    render_post_provision_summary(&result, recovery_key_file.as_deref(), mode)?;
    Ok(())
}

fn resolve_flow(explicit: Option<InitFlow>) -> Result<InitFlow> {
    if let Some(flow) = explicit {
        return Ok(flow);
    }
    Ok(cliclack::select("Setup mode")
        .initial_value(InitFlow::Quickstart)
        .item(
            InitFlow::Quickstart,
            "QuickStart (Recommended)",
            "Pick model & optional name; smart defaults for directories, network & logging",
        )
        .item(
            InitFlow::Custom,
            "Custom",
            "Configure every setting (directories, identity, bind address, endpoints, logging)",
        )
        .interact()?)
}

async fn run_quickstart_prompts(
    args: &InitArgs,
    config: &mut DaemonConfig,
    mode: ColorMode,
) -> Result<(PathBuf, Option<String>, Option<String>, ModelSetupOutcome)> {
    let data_dir = args.data_dir.clone();
    let secrets = SecretEnvOverlay::load(&ServerLayout::new(&data_dir).secrets_env_path())?;
    let model_outcome = run_model_setup(config, &secrets, mode).await?;

    let name_raw: String = cliclack::input("Machine display name (optional; Enter to skip)")
        .placeholder("Eric's O-Machine")
        .default_input(args.name.as_deref().unwrap_or(""))
        .required(false)
        .interact()?;

    Ok((
        data_dir,
        trim_optional(&name_raw),
        args.handle.clone(),
        model_outcome,
    ))
}

async fn run_custom_prompts(
    args: &InitArgs,
    config: &mut DaemonConfig,
    mode: ColorMode,
) -> Result<(PathBuf, Option<String>, Option<String>, ModelSetupOutcome)> {
    cliclack::note(
        "Directory Layout",
        "Keys stay in identity/, API keys in secrets.env, app data in data/, logs in logs/, and agent files in workspace/.\n\
         Your config.toml is never overwritten by the running server.",
    )?;

    let (data_dir, workspace_dir) = prompt_directories(&args.data_dir, config)?;
    config.workspace.dir = workspace_dir;

    let secrets = SecretEnvOverlay::load(&ServerLayout::new(&data_dir).secrets_env_path())?;
    let model_outcome = run_model_setup(config, &secrets, mode).await?;

    config.storage = prompt_storage(&config.storage)?;

    let (display_name, handle) = prompt_identity(args)?;
    let (bind, endpoints, iroh_enabled) = prompt_network(config)?;
    config.server.bind = bind;
    config.server.advertised_endpoints = endpoints;
    config.server.iroh.enabled = iroh_enabled;

    let (log_format, log_file_enabled) = prompt_logging(config)?;
    config.logging.format = log_format;
    config.logging.file.enabled = log_file_enabled;

    Ok((data_dir, display_name, handle, model_outcome))
}

fn prompt_directories(default_root_path: &Path, base: &DaemonConfig) -> Result<(PathBuf, PathBuf)> {
    let default_root = default_root_path.display().to_string();
    let root_raw: String = cliclack::input("Server home directory")
        .default_input(&default_root)
        .validate(|raw: &String| {
            if raw.trim().is_empty() {
                Err("Directory path cannot be empty")
            } else {
                Ok(())
            }
        })
        .interact()?;
    let data_dir = PathBuf::from(root_raw.trim());

    let default_ws = base.workspace.dir.display().to_string();
    let data_dir_for_check = data_dir.clone();
    let base_for_check = base.clone();
    let ws_raw: String = cliclack::input("Agent workspace directory")
        .default_input(&default_ws)
        .validate(move |raw: &String| {
            let mut probe = base_for_check.clone();
            probe.workspace.dir = PathBuf::from(raw.trim());
            probe.validate().map_err(|err| err.to_string())?;
            ServerLayout::from_config(&data_dir_for_check, &probe)
                .map(|_| ())
                .map_err(|err| err.to_string())
        })
        .interact()?;
    Ok((data_dir, PathBuf::from(ws_raw.trim())))
}

fn prompt_storage(current: &StorageSection) -> Result<StorageSection> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum StorageChoice {
        SqliteFs,
        InMemory,
    }
    let initial = if current.is_volatile() {
        StorageChoice::InMemory
    } else {
        StorageChoice::SqliteFs
    };
    let picked = cliclack::select("Storage backend")
        .initial_value(initial)
        .item(
            StorageChoice::SqliteFs,
            "sqlite_fs (Recommended)",
            "Durable local SQLite (WAL) + filesystem blobs under data/",
        )
        .item(
            StorageChoice::InMemory,
            "in_memory",
            "Volatile RAM-only runtime state (resets on restart)",
        )
        .interact()?;
    Ok(match picked {
        StorageChoice::SqliteFs => {
            if current.is_volatile() {
                StorageSection::default()
            } else {
                current.clone()
            }
        }
        StorageChoice::InMemory => StorageSection::InMemory {},
    })
}

fn prompt_identity(args: &InitArgs) -> Result<(Option<String>, Option<String>)> {
    let name_raw: String = cliclack::input("Display name (optional)")
        .placeholder("Eric's O-Machine")
        .default_input(args.name.as_deref().unwrap_or(""))
        .required(false)
        .interact()?;
    let handle_raw: String = cliclack::input("Handle or domain alias (optional)")
        .placeholder("eric.dev")
        .default_input(args.handle.as_deref().unwrap_or(""))
        .required(false)
        .interact()?;
    Ok((trim_optional(&name_raw), trim_optional(&handle_raw)))
}

fn prompt_network(base: &DaemonConfig) -> Result<(String, Vec<String>, bool)> {
    let bind: String = cliclack::input("Listen address")
        .default_input(&base.server.bind)
        .validate(|raw: &String| {
            raw.trim()
                .parse::<SocketAddr>()
                .map(|_| ())
                .map_err(|_| "Enter a valid socket address such as 127.0.0.1:8080 or 0.0.0.0:8080")
        })
        .interact()?;

    let default_ep = if base.server.advertised_endpoints.is_empty() {
        format!("http://{}", bind.trim())
    } else {
        base.server.advertised_endpoints.join(", ")
    };
    let endpoints_raw: String =
        cliclack::input("Public endpoints (comma-separated, used in QR codes)")
            .default_input(&default_ep)
            .required(false)
            .validate(|raw: &String| parse_endpoints_csv(raw).map(|_| ()))
            .interact()?;
    let endpoints = parse_endpoints_csv(&endpoints_raw).map_err(ServerError::Validation)?;
    let iroh_enabled = cliclack::confirm(
        "Enable Iroh QUIC NAT-traversal transport (connect behind NAT without a public IP)?",
    )
    .initial_value(base.server.iroh.enabled)
    .interact()?;
    Ok((bind.trim().to_owned(), endpoints, iroh_enabled))
}

fn prompt_logging(base: &DaemonConfig) -> Result<(LogFormat, bool)> {
    let log_format = cliclack::select("Console log format")
        .initial_value(base.logging.format)
        .item(
            LogFormat::Pretty,
            "Pretty",
            "Colorized human-readable blocks (ideal for local / SSH terminals)",
        )
        .item(
            LogFormat::Compact,
            "Compact",
            "Concise single-line key=value logs",
        )
        .item(
            LogFormat::Json,
            "JSON",
            "Structured NDJSON (ideal for Docker, Loki, ELK, Datadog)",
        )
        .interact()?;

    let log_file_enabled = cliclack::confirm("Save daily log files to logs/ (keeps last 14 days)?")
        .initial_value(base.logging.file.enabled)
        .interact()?;
    Ok((log_format, log_file_enabled))
}

fn prompt_overwrite_if_needed(data_dir: &Path, force_flag: bool) -> Result<Option<bool>> {
    if force_flag {
        return Ok(Some(true));
    }
    let keystore = Keystore::from_layout(&ServerLayout::new(data_dir));
    if !keystore.is_initialized() {
        return Ok(Some(false));
    }
    cliclack::log::warning(format!(
        "An existing identity already lives at '{}'.",
        keystore.identity_dir().display()
    ))?;
    let overwrite = cliclack::confirm("Overwrite existing identity and generate a new MachineId?")
        .initial_value(false)
        .interact()?;
    Ok(overwrite.then_some(true))
}

fn run_provision_with_spinner(params: InitParams) -> Result<crate::cli::init::InitResult> {
    let spinner = ProgressBar::new_spinner();
    let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]);
    spinner.set_style(style);
    spinner.enable_steady_tick(Duration::from_millis(80));
    spinner.set_message("Setting up server identity and configuration...");

    let res = execute_init(params, SystemClock::new().now_ms());
    match &res {
        Ok(_) => spinner.finish_and_clear(),
        Err(_) => spinner.abandon(),
    }
    res
}

fn render_post_provision_summary(
    result: &crate::cli::init::InitResult,
    recovery_key_file: Option<&Path>,
    mode: ColorMode,
) -> Result<()> {
    cliclack::log::success(format!(
        "Machine ID: {}",
        accent(result.machine_id.as_ref(), mode)
    ))?;
    cliclack::log::info(format!(
        "Config: {} ({})",
        result.config_path.display(),
        if result.config_written {
            "written"
        } else {
            "preserved"
        }
    ))?;
    if result.secrets_written {
        cliclack::log::info(format!(
            "Secrets: {} (saved)",
            result.secrets_path.display()
        ))?;
    }

    if let Some(rec_path) = recovery_key_file {
        match write_recovery_key_file_0600(rec_path, &result.layout, &result.recovery_key) {
            Ok(written) => {
                cliclack::note(
                    "CRITICAL · Offline Recovery Key File",
                    format!(
                        "Written with 0600 permissions to:\n\n  {}\n\nStore it in a password manager and delete this handoff file once retrieved.",
                        accent(&written.display().to_string(), mode)
                    ),
                )?;
            }
            Err(err) => {
                cliclack::log::error(format!(
                    "Failed to write recovery key file '{}': {err}. Record the key below so it is not lost:",
                    rec_path.display()
                ))?;
                cliclack::note(
                    "CRITICAL · Offline Recovery Key (Fallback)",
                    format!(
                        "Shown ONCE and never saved to disk:\n\n  {}",
                        accent(&result.recovery_key.to_recovery_string(), mode)
                    ),
                )?;
                return Err(err);
            }
        }
    } else {
        cliclack::note(
            "CRITICAL · Offline Recovery Key",
            format!(
                "Shown ONCE and never saved to disk. Store this key in a password manager — it lets you rotate signing.key without losing your MachineId:\n\n  {}",
                accent(&result.recovery_key.to_recovery_string(), mode)
            ),
        )?;
    }

    let _saved = cliclack::confirm("I have safely recorded my offline Recovery Key")
        .initial_value(true)
        .interact()?;

    let launch_cmd = format_serve_launch_command(
        result.layout.root_dir(),
        &result.config_path,
        &default_data_dir(),
    );
    cliclack::outro(format!("All set! Launch your server with:\n  {launch_cmd}"))?;
    Ok(())
}

struct WizardReview<'a> {
    flow: InitFlow,
    data_dir: &'a Path,
    cfg: &'a DaemonConfig,
    display_name: Option<&'a str>,
    handle: Option<&'a str>,
    secret_entries: &'a BTreeMap<String, String>,
    probe_verified: bool,
    mode: ColorMode,
}

fn render_review_table(review: &WizardReview<'_>) -> String {
    let model_label = if review.probe_verified {
        format!("{} (✓ verified)", review.cfg.kernel.default_model)
    } else {
        review.cfg.kernel.default_model.clone()
    };
    let credentials_label = if review.secret_entries.is_empty() {
        "Existing credentials".to_owned()
    } else {
        let keys: Vec<&str> = review.secret_entries.keys().map(String::as_str).collect();
        format!("Save {} to secrets.env", keys.join(", "))
    };
    let rows = vec![
        ("Setup Mode", review.flow.as_str().to_owned()),
        ("Default Model", model_label),
        ("Credentials", credentials_label),
        ("Home Dir", review.data_dir.display().to_string()),
        ("Workspace", review.cfg.workspace.dir.display().to_string()),
        ("Storage", review.cfg.storage.backend_name().to_owned()),
        (
            "Display Name",
            review.display_name.unwrap_or("<unset>").to_owned(),
        ),
        ("Handle", review.handle.unwrap_or("<unset>").to_owned()),
        ("Bind", review.cfg.server.bind.clone()),
        (
            "Endpoints",
            if review.cfg.server.advertised_endpoints.is_empty() {
                "<auto>".to_owned()
            } else {
                review.cfg.server.advertised_endpoints.join(", ")
            },
        ),
        (
            "Iroh Transport",
            if review.cfg.server.iroh.enabled {
                format!("enabled (relay_mode={})", review.cfg.server.iroh.relay_mode)
            } else {
                "off".to_owned()
            },
        ),
        (
            "Logging",
            format!(
                "{} · file={}",
                review.cfg.logging.format.as_str(),
                if review.cfg.logging.file.enabled {
                    "daily (14)"
                } else {
                    "off"
                }
            ),
        ),
    ];
    render_kv_borderless(
        &rows,
        review.mode,
        terminal_width().map(|w| w.saturating_sub(8)),
    )
}

fn parse_endpoints_csv(raw: &str) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_direct_endpoint_url(trimmed).map_err(|err| err.to_string())?;
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

fn trim_optional(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
