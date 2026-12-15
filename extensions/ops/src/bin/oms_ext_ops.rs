// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-managed and standalone daemon entrypoint for `oms-ext-ops`.
//!
//! Supports two symmetric launch modes over `WS /v1/extension`:
//! 1. **`oms` Host-Managed Mode**: launched by `oms` with `OMACHINE_EXT_*` +
//!    `OMACHINE_OPS_CONTROL_TOKEN` ephemeral in-memory tokens.
//! 2. **Standalone Sidecar Mode**: `oms-ext-ops serve --endpoint ... --token-file ... --control-token-file ...`.

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use om_ext_ops::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_EXT_ENDPOINT, OMACHINE_EXT_SOURCE_ID,
    OMACHINE_EXT_TOKEN, OMACHINE_OPS_CLI_DIR, OMACHINE_OPS_CONTROL_TOKEN,
    OMACHINE_OPS_CONTROL_TOKEN_FILE, OMACHINE_OPS_ENDPOINT, OMACHINE_OPS_EXTENSIONS_DIR,
    OMACHINE_OPS_OM_BIN, OMACHINE_OPS_SOURCE_ID, OMACHINE_OPS_TOKEN, OMACHINE_OPS_TOKEN_FILE,
    capture_safe_child_baseline_env, default_cli_dir, has_host_env, init_daemon_tracing,
    read_non_empty_var, read_secret_var, resolve_om_binary,
};
use om_ext_ops::{OPS_EXTENSION_ID, OmRunner, OmRunnerConfig, OpsError, OpsHandler, Result};
use proto::SourceId;
use proto::event::Source;
use sdk::daemon::run_extension_daemon;
use sdk::{ClientConfig, ExtensionClient, ExtensionClientConfig, OMachineClient};
use tracing::{error, info};
use zeroize::Zeroizing;

const MAX_TOKEN_FILE_BYTES: u64 = 8_192;

#[derive(Parser)]
#[command(
    name = "oms-ext-ops",
    version,
    about = "O-Machine host-managed self-administration extension daemon"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Connect to an O-Machine server over Extension Plane and serve `ext_ops_control__om`.
    Serve(Box<ServeArgs>),
}

#[derive(Args)]
struct ServeArgs {
    /// O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated.
    #[arg(long = "endpoint", value_delimiter = ',', env = OMACHINE_OPS_ENDPOINT)]
    endpoints: Vec<String>,
    /// Extension Plane bearer token bound to `ext:ops`.
    #[arg(long, env = OMACHINE_OPS_TOKEN, hide_env_values = true)]
    token: Option<String>,
    /// Path to a non-world-readable Extension Plane bearer token file.
    #[arg(long, env = OMACHINE_OPS_TOKEN_FILE)]
    token_file: Option<PathBuf>,
    /// Control-Plane-only bearer token injected into child `om` commands.
    #[arg(long, env = OMACHINE_OPS_CONTROL_TOKEN, hide_env_values = true)]
    control_token: Option<String>,
    /// Path to a non-world-readable Control-Plane-only bearer token file.
    #[arg(long, env = OMACHINE_OPS_CONTROL_TOKEN_FILE)]
    control_token_file: Option<PathBuf>,
    /// Permit plaintext `http://`/`ws://` connections to non-loopback endpoints.
    #[arg(long, env = OMACHINE_ALLOW_INSECURE_HTTP, default_value_t = false)]
    allow_insecure_http: bool,
    /// Authoritative `SourceId` bound to the Extension Plane token (default `"ext:ops"`).
    #[arg(long, env = OMACHINE_OPS_SOURCE_ID)]
    source: Option<String>,
    /// Explicit path to the `om` CLI binary (defaults to sibling of `oms-ext-ops`).
    #[arg(long, env = OMACHINE_OPS_OM_BIN)]
    om_bin: Option<PathBuf>,
    /// Private writable directory passed as `OMACHINE_CLI_DIR` to child `om` processes.
    #[arg(long, env = OMACHINE_OPS_CLI_DIR)]
    cli_dir: Option<PathBuf>,
    /// Optional host `<data-dir>/extensions` directory scanned for pre-installed `om-<id>` CLIs.
    #[arg(long, env = OMACHINE_OPS_EXTENSIONS_DIR)]
    extensions_dir: Option<PathBuf>,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("endpoints", &self.endpoints)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("token_file", &self.token_file)
            .field(
                "control_token",
                &self.control_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("control_token_file", &self.control_token_file)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("source", &self.source)
            .field("om_bin", &self.om_bin)
            .field("cli_dir", &self.cli_dir)
            .field("extensions_dir", &self.extensions_dir)
            .finish()
    }
}

struct ResolvedLaunch {
    omachine: OMachineClient,
    source: Source,
    runner_cfg: OmRunnerConfig,
    host_managed: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    init_daemon_tracing();
    let cli = DaemonCli::parse();
    let args = match cli.command {
        Some(DaemonCommand::Serve(serve)) => *serve,
        None => cli.serve,
    };

    if let Err(err) = run(args).await {
        error!(error = %err, "oms-ext-ops exited with error");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: ServeArgs) -> Result<()> {
    let launch = resolve_launch(&args)?;
    let runner = Arc::new(OmRunner::new(launch.runner_cfg)?);
    let registration = OpsHandler::registration(launch.source.clone())?;

    let ext_client = ExtensionClient::connect_with_config(
        launch.omachine.clone(),
        registration,
        ExtensionClientConfig::default(),
    );
    let sender = ext_client.sender();
    let handler = Arc::new(OpsHandler::new(runner, launch.omachine, sender));

    info!(
        source_id = %launch.source.id,
        host_managed = launch.host_managed,
        "oms-ext-ops initialized"
    );

    run_extension_daemon(ext_client, handler).await;
    info!("oms-ext-ops stopped cleanly");
    Ok(())
}

fn resolve_launch(args: &ServeArgs) -> Result<ResolvedLaunch> {
    let has_explicit =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();
    let (endpoints, ext_token, source_id, allow_insecure_http, host_managed) = if !has_explicit
        && has_host_env()
    {
        let endpoint = read_non_empty_var(OMACHINE_EXT_ENDPOINT)
            .ok_or_else(|| OpsError::InvalidArgument(format!("missing {OMACHINE_EXT_ENDPOINT}")))?;
        let token = read_secret_var(OMACHINE_EXT_TOKEN)
            .ok_or_else(|| OpsError::InvalidArgument(format!("missing {OMACHINE_EXT_TOKEN}")))?;
        let raw_source = read_non_empty_var(OMACHINE_EXT_SOURCE_ID)
            .unwrap_or_else(|| format!("ext:{OPS_EXTENSION_ID}"));
        let source_id = SourceId::new(&raw_source).map_err(|err| {
            OpsError::InvalidArgument(format!("invalid {OMACHINE_EXT_SOURCE_ID}: {err}"))
        })?;
        (
            vec![endpoint],
            token,
            source_id,
            args.allow_insecure_http,
            true,
        )
    } else {
        if args.endpoints.is_empty() {
            return Err(OpsError::InvalidArgument(format!(
                "missing --endpoint / {OMACHINE_OPS_ENDPOINT}"
            )));
        }
        let token = resolve_secret(
            args.token.as_deref(),
            args.token_file.as_ref(),
            "Extension Plane token",
        )?;
        let raw_source = args
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("ext:{OPS_EXTENSION_ID}"), ToOwned::to_owned);
        let source_id = SourceId::new(&raw_source)
            .map_err(|err| OpsError::InvalidArgument(format!("invalid --source: {err}")))?;
        (
            args.endpoints.clone(),
            token,
            source_id,
            args.allow_insecure_http,
            false,
        )
    };

    let control_token = resolve_secret(
        args.control_token.as_deref(),
        args.control_token_file.as_ref(),
        "Control Plane token (--control-token / --control-token-file)",
    )?;
    let om_bin = resolve_om_binary(args.om_bin.clone())?;
    let cli_dir = args.cli_dir.clone().unwrap_or_else(default_cli_dir);
    let primary_endpoint = endpoints[0].clone();

    let mut client_cfg = ClientConfig::with_endpoints(endpoints, ext_token.as_str());
    if allow_insecure_http {
        client_cfg.allow_insecure_http = true;
    }
    let omachine = OMachineClient::new(client_cfg).map_err(|err| {
        OpsError::InvalidArgument(format!("failed to construct SDK client: {err}"))
    })?;

    let source = Source::new(source_id, "extension");
    let runner_cfg = OmRunnerConfig {
        om_bin,
        endpoint: primary_endpoint,
        control_token,
        cli_dir,
        extensions_dir: args.extensions_dir.clone(),
        allow_insecure_http,
        baseline_env: capture_safe_child_baseline_env(),
    };

    Ok(ResolvedLaunch {
        omachine,
        source,
        runner_cfg,
        host_managed,
    })
}

fn resolve_secret(
    inline: Option<&str>,
    file: Option<&PathBuf>,
    label: &str,
) -> Result<Zeroizing<String>> {
    if let Some(raw) = inline.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Zeroizing::new(raw.to_owned()));
    }
    if let Some(path) = file {
        let (tok, _) =
            host::fs::read_secret_token_file(path, MAX_TOKEN_FILE_BYTES).map_err(|err| {
                OpsError::InvalidArgument(format!(
                    "failed to read {label} from '{}': {err}",
                    path.display()
                ))
            })?;
        return Ok(tok);
    }
    Err(OpsError::InvalidArgument(format!("missing {label}")))
}
