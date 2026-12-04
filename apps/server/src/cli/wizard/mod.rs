// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Streaming interactive SSH onboarding wizard for `o-machine-server init` built with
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

use gateway::protocol::normalize_endpoint_url;
use indicatif::{ProgressBar, ProgressStyle};
use kernel::SystemClock;

use crate::cli::init::{InitArgs, InitFlow, InitParams, execute_init};
use crate::cli::theme::{ColorMode, accent, render_header, render_kv_table};
use crate::cli::wizard::model::{ModelSetupOutcome, run_model_setup};
use crate::config::{DaemonConfig, LogFormat};
use crate::env::SecretEnvOverlay;
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::ServerLayout;

/// Launches the interactive streaming setup wizard seeded with `config` (`Default < env < CLI`)
/// and feeds collected answers into [`execute_init`].
pub(super) async fn run_interactive_init(args: &InitArgs, mut config: DaemonConfig) -> Result<()> {
    let mode = ColorMode::detect();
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
    let force = prompt_overwrite_if_needed(&data_dir, args.force)?;

    let preview = build_review_table(
        flow,
        &data_dir,
        &config,
        display_name.as_deref(),
        handle.as_deref(),
        &model_outcome.secret_entries,
        model_outcome.probe_verified,
        mode,
    );
    cliclack::note("Configuration Summary", preview)?;

    let confirmed = cliclack::confirm("Initialize O-Machine server with these settings?")
        .initial_value(true)
        .interact()?;
    if !confirmed {
        cliclack::outro_cancel("Setup cancelled. No files were written.")?;
        return Ok(());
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
    render_post_provision_summary(&result, mode)?;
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
        "Partitioned Host Layout",
        "Keys live in identity/ (0600), static API keys in secrets.env (0600), data in data/, logs in logs/, and agent files in workspace/.\n\
         Your operator config.toml is never overwritten by the running daemon.",
    )?;

    let (data_dir, workspace_dir) = prompt_directories(&args.data_dir, config)?;
    config.workspace.dir = workspace_dir;

    let secrets = SecretEnvOverlay::load(&ServerLayout::new(&data_dir).secrets_env_path())?;
    let model_outcome = run_model_setup(config, &secrets, mode).await?;

    cliclack::log::info(format!(
        "Storage backend: {} (identity, config.toml & secrets.env persist on disk; sqlite+fs coming next)",
        config.storage.backend_name()
    ))?;

    let (display_name, handle) = prompt_identity(args)?;
    let (bind, endpoints) = prompt_network(config)?;
    config.server.bind = bind;
    config.server.advertised_endpoints = endpoints;

    let (log_format, log_file_enabled) = prompt_logging(config)?;
    config.logging.format = log_format;
    config.logging.file.enabled = log_file_enabled;

    Ok((data_dir, display_name, handle, model_outcome))
}

fn prompt_directories(default_root_path: &Path, base: &DaemonConfig) -> Result<(PathBuf, PathBuf)> {
    let default_root = default_root_path.display().to_string();
    let root_raw: String = cliclack::input("Server home directory (--data-dir)")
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
    let ws_raw: String = cliclack::input("Isolated cloud agent workspace directory")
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

fn prompt_identity(args: &InitArgs) -> Result<(Option<String>, Option<String>)> {
    let name_raw: String = cliclack::input("Human-readable display name (optional)")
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

fn prompt_network(base: &DaemonConfig) -> Result<(String, Vec<String>)> {
    let bind: String = cliclack::input("TCP socket bind address")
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
        cliclack::input("Advertised HTTP(S) endpoints (comma-separated, used in QR codes)")
            .default_input(&default_ep)
            .required(false)
            .validate(|raw: &String| parse_endpoints_csv(raw).map(|_| ()))
            .interact()?;
    let endpoints = parse_endpoints_csv(&endpoints_raw).map_err(ServerError::Validation)?;
    Ok((bind.trim().to_owned(), endpoints))
}

fn prompt_logging(base: &DaemonConfig) -> Result<(LogFormat, bool)> {
    let log_format = cliclack::select("Diagnostic log format (stderr)")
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

    let log_file_enabled =
        cliclack::confirm("Enable non-blocking daily rolling log files in logs/ (max 14 files)?")
            .initial_value(base.logging.file.enabled)
            .interact()?;
    Ok((log_format, log_file_enabled))
}

fn prompt_overwrite_if_needed(data_dir: &Path, force_flag: bool) -> Result<bool> {
    if force_flag {
        return Ok(true);
    }
    let keystore = Keystore::from_layout(&ServerLayout::new(data_dir));
    if !keystore.is_initialized() {
        return Ok(false);
    }
    cliclack::log::warning(format!(
        "An existing identity already lives at '{}'.",
        keystore.identity_dir().display()
    ))?;
    let overwrite = cliclack::confirm("Overwrite existing identity and generate a new MachineId?")
        .initial_value(false)
        .interact()?;
    Ok(overwrite)
}

fn run_provision_with_spinner(params: InitParams) -> Result<crate::cli::init::InitResult> {
    let spinner = ProgressBar::new_spinner();
    let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
        .unwrap_or_else(|_| ProgressStyle::default_spinner())
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "✓"]);
    spinner.set_style(style);
    spinner.enable_steady_tick(Duration::from_millis(80));
    spinner.set_message("Creating 0700 layout, 0600 Ed25519 identity, and atomic config...");

    let res = execute_init(params, SystemClock::new().now_ms());
    match &res {
        Ok(_) => spinner.finish_and_clear(),
        Err(_) => spinner.abandon(),
    }
    res
}

fn render_post_provision_summary(
    result: &crate::cli::init::InitResult,
    mode: ColorMode,
) -> Result<()> {
    cliclack::log::success(format!(
        "Generated cryptographic MachineId: {}",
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
            "Secrets: {} (0600 updated)",
            result.secrets_path.display()
        ))?;
    }

    cliclack::note(
        "CRITICAL · Offline Recovery Key (shown ONCE, never saved to disk)",
        format!(
            "Store this key in a password manager. It lets you rotate signing.key without losing your MachineId:\n\n  {}",
            accent(&result.recovery_key.to_recovery_string(), mode)
        ),
    )?;

    let _saved = cliclack::confirm("I have safely recorded my offline Recovery Key")
        .initial_value(true)
        .interact()?;

    cliclack::outro(format!(
        "All set! Launch your server with:\n  o-machine-server serve --data-dir {}",
        result.layout.root_dir().display()
    ))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_review_table(
    flow: InitFlow,
    data_dir: &Path,
    cfg: &DaemonConfig,
    display_name: Option<&str>,
    handle: Option<&str>,
    secret_entries: &BTreeMap<String, String>,
    probe_verified: bool,
    mode: ColorMode,
) -> String {
    let model_label = if probe_verified {
        format!("{} (✓ verified)", cfg.kernel.default_model)
    } else {
        cfg.kernel.default_model.clone()
    };
    let credentials_label = if secret_entries.is_empty() {
        "Process env / existing secrets.env".to_owned()
    } else {
        let keys: Vec<&str> = secret_entries.keys().map(String::as_str).collect();
        format!("Write {} to 0600 secrets.env", keys.join(", "))
    };
    let rows = vec![
        ("Setup Mode", flow.as_str().to_owned()),
        ("Default Model", model_label),
        ("Credentials", credentials_label),
        ("Home Dir", data_dir.display().to_string()),
        ("Workspace", cfg.workspace.dir.display().to_string()),
        ("Storage", cfg.storage.backend_name().to_owned()),
        ("Display Name", display_name.unwrap_or("<unset>").to_owned()),
        ("Handle", handle.unwrap_or("<unset>").to_owned()),
        ("Bind", cfg.server.bind.clone()),
        (
            "Endpoints",
            if cfg.server.advertised_endpoints.is_empty() {
                "<auto>".to_owned()
            } else {
                cfg.server.advertised_endpoints.join(", ")
            },
        ),
        (
            "Logging",
            format!(
                "{} · file={}",
                cfg.logging.format.as_str(),
                if cfg.logging.file.enabled {
                    "daily (14)"
                } else {
                    "off"
                }
            ),
        ),
    ];
    render_kv_table(&rows, mode)
}

fn parse_endpoints_csv(raw: &str) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_endpoint_url(trimmed).map_err(|err| err.to_string())?;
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
