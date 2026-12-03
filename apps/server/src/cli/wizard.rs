// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Streaming interactive SSH onboarding wizard for `o-machine-server init` built with
//! `cliclack`, `indicatif`, `owo-colors`, and `comfy-table`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gateway::protocol::normalize_endpoint_url;
use indicatif::{ProgressBar, ProgressStyle};
use kernel::SystemClock;
use oracle::{ModelCatalog, discover_providers_from_process_env};

use crate::cli::init::{InitArgs, InitParams, execute_init};
use crate::cli::theme::{ColorMode, accent, render_header, render_kv_table};
use crate::config::{DaemonConfig, LogFormat, StorageSection};
use crate::error::{Result, ServerError};
use crate::keystore::Keystore;
use crate::layout::ServerLayout;

/// Launches the interactive streaming setup wizard seeded with `base_config` (`Default < env < CLI`)
/// and feeds collected answers into [`execute_init`].
pub(super) fn run_interactive_init(args: &InitArgs, mut config: DaemonConfig) -> Result<()> {
    let mode = ColorMode::detect();
    println!();
    cliclack::intro(render_header("Interactive Setup", mode))?;
    cliclack::note(
        "Partitioned Host Layout",
        "Keys live in identity/ (0600), runtime data in data/, logs in logs/, and agent files in workspace/.\n\
         Your operator config.toml is never overwritten by the running daemon.",
    )?;

    let (data_dir, workspace_dir) = prompt_directories(&args.data_dir, &config)?;
    config.workspace.dir = workspace_dir;
    config.storage = prompt_storage()?;
    let (display_name, handle) = prompt_identity(args)?;
    let (bind, endpoints) = prompt_network(&config)?;
    config.server.bind = bind;
    config.server.advertised_endpoints = endpoints;
    let (log_format, log_file_enabled, default_model) = prompt_logging_and_model(&config)?;
    config.logging.format = log_format;
    config.logging.file.enabled = log_file_enabled;
    config.kernel.default_model = default_model;

    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| ServerLayout::new(&data_dir).default_config_path());
    let force = prompt_overwrite_if_needed(&data_dir, args.force)?;

    let preview = build_review_table(
        &data_dir,
        &config,
        display_name.as_deref(),
        handle.as_deref(),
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
        force,
    };

    let result = run_provision_with_spinner(params)?;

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
        data_dir.display()
    ))?;
    Ok(())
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

fn prompt_storage() -> Result<StorageSection> {
    let selected = cliclack::select("Select persistence backend")
        .item(
            StorageSection::InMemory {}.backend_name(),
            "In-Memory (development / volatile)",
            "Identity & config persist on disk; runtime events/tokens reset on restart (sqlite+fs coming next)",
        )
        .interact()?;
    StorageSection::from_backend_name(selected).map_err(ServerError::InvalidArgument)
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

fn prompt_logging_and_model(base: &DaemonConfig) -> Result<(LogFormat, bool, String)> {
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

    let detected = discover_providers_from_process_env(&ModelCatalog::builtin());
    if detected.is_empty() {
        cliclack::log::warning(
            "No LLM API keys detected in current environment (export OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY or edit [oracle] later).",
        )?;
    } else {
        let mut names: Vec<&str> = detected.keys().map(String::as_str).collect();
        names.sort_unstable();
        cliclack::log::info(format!(
            "Detected {} LLM provider(s) from environment: {}",
            names.len(),
            names.join(", ")
        ))?;
    }

    let default_model: String = cliclack::input("Default model alias or provider/model ID")
        .default_input(&base.kernel.default_model)
        .validate(|raw: &String| {
            if raw.trim().is_empty() {
                Err("Default model cannot be empty")
            } else {
                Ok(())
            }
        })
        .interact()?;
    Ok((
        log_format,
        log_file_enabled,
        default_model.trim().to_owned(),
    ))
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
    spinner.set_message("Creating 0700 layout, 0600 Ed25519 identity, and atomic config.toml...");

    let res = execute_init(params, SystemClock::new().now_ms());
    match &res {
        Ok(_) => spinner.finish_and_clear(),
        Err(_) => spinner.abandon(),
    }
    res
}

fn build_review_table(
    data_dir: &Path,
    cfg: &DaemonConfig,
    display_name: Option<&str>,
    handle: Option<&str>,
    mode: ColorMode,
) -> String {
    let rows = vec![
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
        ("Default Model", cfg.kernel.default_model.clone()),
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
