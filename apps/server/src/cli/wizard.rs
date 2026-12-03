// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Streaming interactive SSH onboarding wizard for `o-machine-server init` built with
//! `cliclack`, `indicatif`, `owo-colors`, and `comfy-table`.

use std::net::SocketAddr;
use std::path::{Component, PathBuf};
use std::time::Duration;

use gateway::protocol::normalize_endpoint_url;
use indicatif::{ProgressBar, ProgressStyle};
use kernel::SystemClock;
use oracle::{ModelCatalog, discover_providers_from_process_env};

use crate::cli::init::{InitArgs, InitParams, execute_init};
use crate::cli::theme::{ColorMode, accent, render_header, render_kv_table};
use crate::config::{CONFIG_FILE_NAME, LogFormat, StorageSection};
use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;

/// Launches the interactive streaming setup wizard and feeds collected answers into [`execute_init`].
pub(super) fn run_interactive_init(defaults: &InitArgs) -> Result<()> {
    let mode = ColorMode::detect();
    println!();
    cliclack::intro(render_header("Interactive Setup", mode))?;
    cliclack::note(
        "Partitioned Host Layout",
        "Keys live in identity/ (0600), runtime data in data/, logs in logs/, and agent files in workspace/.\n\
         Your operator config.toml is never overwritten by the running daemon.",
    )?;

    let (data_dir, workspace_dir) = prompt_directories(defaults)?;
    let storage = prompt_storage()?;
    let (display_name, handle) = prompt_identity(defaults)?;
    let (bind, endpoints) = prompt_network(defaults)?;
    let (log_format, log_file_enabled, default_model) = prompt_logging_and_model(defaults)?;

    let config_path = defaults
        .config
        .clone()
        .unwrap_or_else(|| data_dir.join(CONFIG_FILE_NAME));
    let force = prompt_overwrite_if_needed(&data_dir, defaults.force)?;

    let preview = build_review_table(
        &data_dir,
        &workspace_dir,
        &storage,
        display_name.as_deref(),
        handle.as_deref(),
        &bind,
        &endpoints,
        log_format,
        log_file_enabled,
        &default_model,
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
        bind,
        storage,
        workspace_dir,
        log_format,
        log_file_enabled,
        default_model,
        display_name,
        handle,
        endpoints,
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

fn prompt_directories(defaults: &InitArgs) -> Result<(PathBuf, PathBuf)> {
    let default_root = defaults.data_dir.display().to_string();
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

    let default_ws = defaults.workspace.display().to_string();
    let ws_raw: String = cliclack::input("Isolated cloud agent workspace directory")
        .default_input(&default_ws)
        .validate(|raw: &String| validate_workspace_input(raw))
        .interact()?;
    Ok((data_dir, PathBuf::from(ws_raw.trim())))
}

fn prompt_storage() -> Result<StorageSection> {
    let selected = cliclack::select("Select persistence backend")
        .item(
            "in_memory",
            "In-Memory (development / volatile)",
            "Identity & config persist on disk; runtime events/tokens reset on restart (sqlite+fs coming next)",
        )
        .interact()?;
    StorageSection::from_backend_name(selected).map_err(ServerError::InvalidArgument)
}

fn prompt_identity(defaults: &InitArgs) -> Result<(Option<String>, Option<String>)> {
    let name_raw: String = cliclack::input("Human-readable display name (optional)")
        .placeholder("Eric's O-Machine")
        .default_input(defaults.name.as_deref().unwrap_or(""))
        .required(false)
        .interact()?;
    let handle_raw: String = cliclack::input("Handle or domain alias (optional)")
        .placeholder("eric.dev")
        .default_input(defaults.handle.as_deref().unwrap_or(""))
        .required(false)
        .interact()?;
    Ok((trim_optional(&name_raw), trim_optional(&handle_raw)))
}

fn prompt_network(defaults: &InitArgs) -> Result<(String, Vec<String>)> {
    let bind: String = cliclack::input("TCP socket bind address")
        .default_input(&defaults.bind)
        .validate(|raw: &String| {
            raw.trim()
                .parse::<SocketAddr>()
                .map(|_| ())
                .map_err(|_| "Enter a valid socket address such as 127.0.0.1:8080 or 0.0.0.0:8080")
        })
        .interact()?;

    let default_ep = if defaults.endpoints.is_empty() {
        format!("http://{}", bind.trim())
    } else {
        defaults.endpoints.join(", ")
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

fn prompt_logging_and_model(defaults: &InitArgs) -> Result<(LogFormat, bool, String)> {
    let log_format = cliclack::select("Diagnostic log format (stderr)")
        .initial_value(LogFormat::Pretty)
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
            .initial_value(defaults.log_file)
            .interact()?;

    let detected = discover_providers_from_process_env(&ModelCatalog::builtin());
    if detected.is_empty() {
        cliclack::log::warning(
            "No LLM API keys detected in current environment (you can export OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY or edit [oracle] later).",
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
        .default_input(&defaults.default_model)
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

fn prompt_overwrite_if_needed(data_dir: &PathBuf, force_flag: bool) -> Result<bool> {
    if force_flag {
        return Ok(true);
    }
    let keystore = crate::keystore::Keystore::from_layout(&ServerLayout::new(data_dir));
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

#[allow(clippy::too_many_arguments)]
fn build_review_table(
    data_dir: &std::path::Path,
    workspace_dir: &std::path::Path,
    storage: &StorageSection,
    display_name: Option<&str>,
    handle: Option<&str>,
    bind: &str,
    endpoints: &[String],
    log_format: LogFormat,
    log_file_enabled: bool,
    default_model: &str,
    mode: ColorMode,
) -> String {
    let rows = vec![
        ("Home Dir", data_dir.display().to_string()),
        ("Workspace", workspace_dir.display().to_string()),
        ("Storage", storage.backend_name().to_owned()),
        ("Display Name", display_name.unwrap_or("<unset>").to_owned()),
        ("Handle", handle.unwrap_or("<unset>").to_owned()),
        ("Bind", bind.to_owned()),
        (
            "Endpoints",
            if endpoints.is_empty() {
                "<auto>".to_owned()
            } else {
                endpoints.join(", ")
            },
        ),
        (
            "Logging",
            format!(
                "{} · file={}",
                log_format.as_str(),
                if log_file_enabled {
                    "daily (14)"
                } else {
                    "off"
                }
            ),
        ),
        ("Default Model", default_model.to_owned()),
    ];
    render_kv_table(&rows, mode)
}

fn validate_workspace_input(raw: &str) -> std::result::Result<(), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Workspace path cannot be empty");
    }
    let path = PathBuf::from(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Workspace path must not contain '..'");
    }
    if trimmed == "." || trimmed == "identity" || trimmed.starts_with("identity/") {
        return Err("Workspace cannot overlap the root or identity/ directory");
    }
    Ok(())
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
