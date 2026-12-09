// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone universal real-time embodied dual-brain extension daemon (`oms-ext-embodied`).
//!
//! Supports two seamless launch modes over the single-track `ExtensionPlane` (`WS /v1/extension`):
//! 1. **`oms` `ExtensionHost` Supervised Mode**: launched with no args and host-injected
//!    `OMACHINE_EXT_*` env vars (`extension.toml` + live declarative `[config]` hot reload).
//! 2. **Standalone / Edge Sidecar Mode**: `oms-ext-embodied serve --endpoint ... --token ... --data-dir ... --ws-listen ...`
//!    (allowing low-latency `< 1 ms` LAN placement next to a game PC or robot controller).

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use om_ext_embodied::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_EMBODIED_CONTROL_NAMESPACE, OMACHINE_EMBODIED_DATA_DIR,
    OMACHINE_EMBODIED_ENDPOINT, OMACHINE_EMBODIED_MASTER_KEY_FILE, OMACHINE_EMBODIED_SOURCE_ID,
    OMACHINE_EMBODIED_TOKEN, OMACHINE_EMBODIED_TOKEN_FILE, OMACHINE_EMBODIED_WS_LISTEN,
    default_data_dir, has_supervised_env, init_daemon_tracing, load_fallback_config,
    try_load_supervised_env,
};
use om_ext_embodied::{
    EMBODIED_CONTROL_NAMESPACE, EMBODIED_EXTENSION_ID, EmbodiedError, EmbodiedLayout,
    EmbodiedManager, Result,
};
use proto::SourceId;
use proto::event::Source;
use sdk::daemon::run_extension_daemon;
use sdk::{ClientConfig, ExtensionClient, ExtensionClientConfig, OMachineClient};
use tracing::{error, info, warn};
use zeroize::Zeroizing;

const MAX_STANDALONE_TOKEN_FILE_BYTES: u64 = 8_192;

#[derive(Parser)]
#[command(
    name = "oms-ext-embodied",
    version,
    about = "O-Machine universal real-time embodied dual-brain runtime extension daemon"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Connect to O-Machine over Extension Plane and serve embodied tools, hooks, and Control RPCs.
    Serve(Box<ServeArgs>),
}

#[derive(Args)]
struct ServeArgs {
    /// O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated for failover.
    #[arg(
        long = "endpoint",
        value_delimiter = ',',
        env = OMACHINE_EMBODIED_ENDPOINT
    )]
    endpoints: Vec<String>,
    /// Authenticated bearer token with Extension Plane access (`planes.extension = true`).
    #[arg(long, env = OMACHINE_EMBODIED_TOKEN, hide_env_values = true)]
    token: Option<String>,
    /// Path to a non-world-readable bearer token file.
    #[arg(long, env = OMACHINE_EMBODIED_TOKEN_FILE)]
    token_file: Option<PathBuf>,
    /// Permit plaintext `http://`/`ws://` connections to non-loopback endpoints.
    #[arg(long, env = OMACHINE_ALLOW_INSECURE_HTTP, default_value_t = false)]
    allow_insecure_http: bool,
    /// Authoritative `SourceId` bound to the bearer token (default `"ext:embodied"`).
    #[arg(long, env = OMACHINE_EMBODIED_SOURCE_ID)]
    source: Option<String>,
    /// Private `0700` data directory holding `master.key` and `embodied.vault`.
    #[arg(long, env = OMACHINE_EMBODIED_DATA_DIR)]
    data_dir: Option<PathBuf>,
    /// Optional explicit path to a `0400`/`0600` 32-byte master encryption key file.
    #[arg(long, env = OMACHINE_EMBODIED_MASTER_KEY_FILE)]
    master_key_file: Option<PathBuf>,
    /// Optional Reverse-WS bind address override (e.g. `127.0.0.1:9470`, `127.0.0.1:0`, or `""`).
    #[arg(long, env = OMACHINE_EMBODIED_WS_LISTEN)]
    ws_listen: Option<String>,
    /// Optional Control Plane namespace override for multi-instance nodes (defaults from `--source`).
    #[arg(
        long,
        env = OMACHINE_EMBODIED_CONTROL_NAMESPACE,
        conflicts_with = "no_control_namespace"
    )]
    control_namespace: Option<String>,
    /// Run in capability-only mode without registering a `<namespace>.*` Control Plane service.
    #[arg(long, conflicts_with = "control_namespace", default_value_t = false)]
    no_control_namespace: bool,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServeArgs")
            .field("endpoints", &self.endpoints)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("token_file", &self.token_file)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("source", &self.source)
            .field("data_dir", &self.data_dir)
            .field("master_key_file", &self.master_key_file)
            .field("ws_listen", &self.ws_listen)
            .field("control_namespace", &self.control_namespace)
            .field("no_control_namespace", &self.no_control_namespace)
            .finish()
    }
}

struct ResolvedLaunch {
    omachine: OMachineClient,
    source: Source,
    data_dir: PathBuf,
    supervised: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = DaemonCli::parse();
    let serve_args = match cli.command {
        Some(DaemonCommand::Serve(args)) => *args,
        None => cli.serve,
    };

    init_daemon_tracing();
    if let Err(err) = run_serve(serve_args).await {
        error!(error = %err, "oms-ext-embodied exited with error");
        eprintln!("oms-ext-embodied: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    let launch = resolve_launch(&args)?;
    let layout = EmbodiedLayout::ensure(&launch.data_dir)?;
    let fallback_config = load_fallback_config(args.ws_listen.as_deref())?;

    let control_namespace = if args.no_control_namespace {
        None
    } else {
        Some(
            proto::resolve_extension_control_namespace(
                &launch.source.id,
                args.control_namespace.as_deref(),
                EMBODIED_CONTROL_NAMESPACE,
            )
            .map_err(EmbodiedError::InvalidArgument)?,
        )
    };

    let registration =
        EmbodiedManager::registration(launch.source.clone(), control_namespace.as_deref());
    let ext_client = ExtensionClient::connect_with_config(
        launch.omachine.clone(),
        registration,
        ExtensionClientConfig::default(),
    );
    let sender = ext_client.sender();

    let manager = EmbodiedManager::start(
        launch.omachine,
        launch.source.id.clone(),
        control_namespace.clone(),
        layout,
        args.master_key_file.as_deref(),
        fallback_config,
        Some(sender),
    )
    .await?;

    let ws_addr = manager.ws_bound_addr().await;
    info!(
        source_id = %launch.source.id,
        control_namespace = ?control_namespace,
        supervised = launch.supervised,
        ws_listen = ?ws_addr,
        "oms-ext-embodied initialized"
    );

    run_extension_daemon(ext_client, std::sync::Arc::clone(&manager)).await;
    manager.shutdown().await;
    info!("oms-ext-embodied stopped cleanly");
    Ok(())
}

fn resolve_launch(args: &ServeArgs) -> Result<ResolvedLaunch> {
    let has_standalone_args =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();

    if !has_standalone_args && has_supervised_env() {
        let env = try_load_supervised_env().map_err(EmbodiedError::InvalidArgument)?;
        let omachine = env.build_client().map_err(|err| {
            EmbodiedError::Transport(format!("build OMachineClient failed: {err}"))
        })?;
        return Ok(ResolvedLaunch {
            omachine,
            source: env.source(),
            data_dir: env.data_dir,
            supervised: true,
        });
    }

    let endpoints: Vec<String> = args
        .endpoints
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if endpoints.is_empty() {
        return Err(EmbodiedError::InvalidArgument(
            "missing O-Machine endpoint (pass --endpoint or run supervised under oms)".to_owned(),
        ));
    }

    let token = load_token(args)?;
    let mut cfg = ClientConfig::with_endpoints(endpoints, token.as_str());
    if args.allow_insecure_http {
        cfg.allow_insecure_http = true;
    }
    let omachine = OMachineClient::new(cfg)
        .map_err(|err| EmbodiedError::Transport(format!("build OMachineClient failed: {err}")))?;

    let raw_source = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("ext:{EMBODIED_EXTENSION_ID}"), str::to_owned);
    let source_id = SourceId::new(raw_source)
        .map_err(|err| EmbodiedError::InvalidArgument(format!("invalid source_id: {err}")))?;
    let data_dir = args.data_dir.clone().unwrap_or_else(default_data_dir);

    Ok(ResolvedLaunch {
        omachine,
        source: Source::new(source_id, "extension"),
        data_dir,
        supervised: false,
    })
}

fn load_token(args: &ServeArgs) -> Result<Zeroizing<String>> {
    if let Some(ref path) = args.token_file {
        let (token, group_or_world_readable) = host::fs::read_secret_token_file(
            path,
            MAX_STANDALONE_TOKEN_FILE_BYTES,
        )
        .map_err(|err| {
            EmbodiedError::InvalidArgument(format!("read token file '{}': {err}", path.display()))
        })?;
        if group_or_world_readable {
            warn!(
                path = %path.display(),
                "token file has permissive group/world permissions (expected 0600 or 0400)"
            );
        }
        return Ok(token);
    }
    if let Some(ref tok) = args.token {
        let trimmed = tok.trim().to_owned();
        if !trimmed.is_empty() {
            return Ok(Zeroizing::new(trimmed));
        }
    }
    Err(EmbodiedError::InvalidArgument(
        "missing bearer token (pass --token, --token-file, or OMACHINE_EMBODIED_TOKEN)".to_owned(),
    ))
}
