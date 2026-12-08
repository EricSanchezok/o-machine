// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone cognitive long-term memory extension daemon (`oms-ext-memory`).
//!
//! Supports two seamless launch modes over the single-track `ExtensionPlane` (`WS /v1/extension`):
//! 1. **`oms` `ExtensionHost` Supervised Mode**: launched with no args and host-injected
//!    `OMACHINE_EXT_*` env vars (`extension.toml` + live declarative `[config]` hot reload).
//! 2. **Standalone / Sidecar Mode**: `oms-ext-memory serve --endpoint ... --token ... --data-dir ...`
//!    (with `OMACHINE_MEMORY_*` fallback env vars).

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use om_ext_memory::env::{
    OMACHINE_ALLOW_INSECURE_HTTP, OMACHINE_MEMORY_DATA_DIR, OMACHINE_MEMORY_ENDPOINT,
    OMACHINE_MEMORY_SOURCE_ID, OMACHINE_MEMORY_TOKEN, OMACHINE_MEMORY_TOKEN_FILE, default_data_dir,
    has_supervised_env, init_daemon_tracing, load_fallback_config, try_load_supervised_env,
};
use om_ext_memory::{MEMORY_EXTENSION_ID, MemoryError, MemoryManager, Result, SqliteBackend};
use proto::SourceId;
use proto::event::Source;
use sdk::daemon::run_extension_daemon;
use sdk::{ClientConfig, ExtensionClient, ExtensionClientConfig, OMachineClient};
use tracing::{error, info, warn};
use zeroize::Zeroizing;

const MAX_STANDALONE_TOKEN_FILE_BYTES: u64 = 8_192;

#[derive(Parser)]
#[command(
    name = "oms-ext-memory",
    version,
    about = "O-Machine cognitive long-term memory extension daemon"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Connect to an O-Machine server over Extension Plane and serve memory hooks, tools, and RPCs.
    Serve(Box<ServeArgs>),
}

#[derive(Args)]
struct ServeArgs {
    /// O-Machine HTTP(S) endpoint URL(s), repeatable or comma-separated for failover.
    #[arg(
        long = "endpoint",
        value_delimiter = ',',
        env = OMACHINE_MEMORY_ENDPOINT
    )]
    endpoints: Vec<String>,
    /// Authenticated bearer token with Extension Plane access (`planes.extension = true`).
    #[arg(long, env = OMACHINE_MEMORY_TOKEN, hide_env_values = true)]
    token: Option<String>,
    /// Path to a non-world-readable bearer token file.
    #[arg(long, env = OMACHINE_MEMORY_TOKEN_FILE)]
    token_file: Option<PathBuf>,
    /// Permit plaintext `http://`/`ws://` connections to non-loopback endpoints.
    #[arg(long, env = OMACHINE_ALLOW_INSECURE_HTTP, default_value_t = false)]
    allow_insecure_http: bool,
    /// Authoritative `SourceId` bound to the bearer token (default `"ext:memory"`).
    #[arg(long, env = OMACHINE_MEMORY_SOURCE_ID)]
    source: Option<String>,
    /// Private data directory holding `memory.db` and cached model weights.
    #[arg(long, env = OMACHINE_MEMORY_DATA_DIR)]
    data_dir: Option<PathBuf>,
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
        error!(error = %err, "oms-ext-memory exited with error");
        eprintln!("oms-ext-memory: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    let launch = resolve_launch(&args)?;
    let fallback_config = load_fallback_config()?;
    let db_path = launch.data_dir.join("memory.db");
    let models_dir = launch.data_dir.join("models");
    let backend = Arc::new(SqliteBackend::open(&db_path).await?);

    let registration = MemoryManager::registration(launch.source.clone());
    let ext_client = ExtensionClient::connect_with_config(
        launch.omachine.clone(),
        registration,
        ExtensionClientConfig::default(),
    );
    let manager = Arc::new(MemoryManager::with_local_onnx(
        db_path.clone(),
        models_dir.clone(),
        launch.source.id.clone(),
        Arc::clone(&backend) as Arc<dyn om_ext_memory::MemoryBackend>,
        launch.omachine,
        fallback_config,
        launch.supervised,
    ));

    info!(
        source_id = %launch.source.id,
        supervised = launch.supervised,
        db_path = %db_path.display(),
        models_dir = %models_dir.display(),
        "oms-ext-memory initialized"
    );

    run_extension_daemon(ext_client, Arc::clone(&manager)).await;

    manager.shutdown().await;
    // Release Arc<MemoryManager> so backend can close cleanly when last owner drops.
    drop(manager);
    if let Ok(owned) = Arc::try_unwrap(backend)
        && let Err(err) = owned.close().await
    {
        error!(error = %err, "failed to close memory.db cleanly");
    }
    info!("oms-ext-memory stopped cleanly");
    Ok(())
}

fn resolve_launch(args: &ServeArgs) -> Result<ResolvedLaunch> {
    let has_standalone_args =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();

    if !has_standalone_args && has_supervised_env() {
        let env = try_load_supervised_env().map_err(MemoryError::InvalidArgument)?;
        let omachine = env
            .build_client()
            .map_err(|err| MemoryError::Transport(format!("build OMachineClient failed: {err}")))?;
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
        return Err(MemoryError::InvalidArgument(
            "missing O-Machine endpoint (pass --endpoint or run supervised under oms)".to_owned(),
        ));
    }

    let token = load_token(args)?;
    let mut cfg = ClientConfig::with_endpoints(endpoints, token.as_str());
    if args.allow_insecure_http {
        cfg.allow_insecure_http = true;
    }
    let omachine = OMachineClient::new(cfg)
        .map_err(|err| MemoryError::Transport(format!("build OMachineClient failed: {err}")))?;

    let raw_source = args
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("ext:{MEMORY_EXTENSION_ID}"), str::to_owned);
    let source_id = SourceId::new(raw_source)
        .map_err(|err| MemoryError::InvalidArgument(format!("invalid source_id: {err}")))?;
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
            MemoryError::InvalidArgument(format!("read token file '{}': {err}", path.display()))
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
    Err(MemoryError::InvalidArgument(
        "missing bearer token (pass --token, --token-file, or OMACHINE_MEMORY_TOKEN)".to_owned(),
    ))
}
