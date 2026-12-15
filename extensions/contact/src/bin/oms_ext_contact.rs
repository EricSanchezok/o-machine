// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Supervised or standalone Contact extension daemon.

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use om_ext_contact::env::{
    OMACHINE_CONTACT_DATA_DIR, OMACHINE_CONTACT_ENDPOINT, OMACHINE_CONTACT_SOURCE_ID,
    OMACHINE_CONTACT_TOKEN, OMACHINE_CONTACT_TOKEN_FILE, default_data_dir, has_supervised_env,
    init_tracing, load_supervised_env,
};
use om_ext_contact::{ContactError, ContactManager, ContactRuntimeConfig, SqliteContactStore};
use proto::SourceId;
use proto::event::Source;
use sdk::daemon::run_extension_daemon;
use sdk::{ClientConfig, ExtensionClient, OMachineClient};
use tracing::{error, info, warn};
use zeroize::Zeroizing;

const MAX_TOKEN_FILE_BYTES: u64 = 8192;

#[derive(Debug, Parser)]
#[command(
    name = "oms-ext-contact",
    version,
    about = "O-Machine federated Contact extension"
)]
struct DaemonCli {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Connect and serve Contact under the O-Machine Extension Plane.
    Serve(Box<ServeArgs>),
}

#[derive(Clone, Args)]
struct ServeArgs {
    /// O-Machine HTTPS endpoint(s), comma-separated for failover.
    #[arg(long = "endpoint", value_delimiter = ',', env = OMACHINE_CONTACT_ENDPOINT)]
    endpoints: Vec<String>,
    /// Extension Plane bearer token; hidden from command help and debug output.
    #[arg(long, env = OMACHINE_CONTACT_TOKEN, hide_env_values = true)]
    token: Option<String>,
    /// File containing a private Extension Plane bearer token.
    #[arg(long, env = OMACHINE_CONTACT_TOKEN_FILE)]
    token_file: Option<PathBuf>,
    /// Authoritative extension `SourceId`; defaults to ext:contact.
    #[arg(long, env = OMACHINE_CONTACT_SOURCE_ID)]
    source_id: Option<String>,
    /// Private directory holding contact.db.
    #[arg(long, env = OMACHINE_CONTACT_DATA_DIR)]
    data_dir: Option<PathBuf>,
    /// Explicitly allow insecure HTTP for a loopback O-Machine server.
    #[arg(long, default_value_t = false)]
    allow_insecure_http: bool,
}

impl fmt::Debug for ServeArgs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServeArgs")
            .field("endpoints", &self.endpoints)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("token_file", &self.token_file)
            .field("source_id", &self.source_id)
            .field("data_dir", &self.data_dir)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

struct ResolvedLaunch {
    client: OMachineClient,
    source: Source,
    data_dir: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = DaemonCli::parse();
    let args = match cli.command {
        Some(DaemonCommand::Serve(args)) => *args,
        None => cli.serve,
    };
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = %error, "oms-ext-contact exited with an error");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: ServeArgs) -> Result<(), ContactError> {
    let launch = resolve_launch(&args)?;
    let database_path = launch.data_dir.join("contact.db");
    let store = Arc::new(SqliteContactStore::open(database_path).await?);
    let manager = Arc::new(
        ContactManager::spawn(
            Arc::clone(&store),
            launch.client.clone(),
            launch.source.id.clone(),
            ContactRuntimeConfig::default(),
        )
        .await?,
    );
    let extension_client =
        ExtensionClient::connect(launch.client, ContactManager::registration(launch.source));
    info!(database = %store.path().display(), "Contact extension started");
    run_extension_daemon(extension_client, Arc::clone(&manager)).await;
    manager.shutdown().await;
    drop(manager);
    if let Ok(store) = Arc::try_unwrap(store)
        && let Err(error) = store.close().await
    {
        warn!(error = %error, "failed to close Contact database cleanly");
    }
    info!("Contact extension stopped cleanly");
    Ok(())
}

fn resolve_launch(args: &ServeArgs) -> Result<ResolvedLaunch, ContactError> {
    let standalone_requested =
        !args.endpoints.is_empty() || args.token.is_some() || args.token_file.is_some();
    if !standalone_requested && has_supervised_env() {
        let env = load_supervised_env().map_err(ContactError::InvalidArgument)?;
        let client = env
            .build_client()
            .map_err(|error| ContactError::Transport(format!("build O-Machine client: {error}")))?;
        return Ok(ResolvedLaunch {
            client,
            source: env.source(),
            data_dir: env.data_dir,
        });
    }
    let endpoints = args
        .endpoints
        .iter()
        .map(|endpoint| endpoint.trim())
        .filter(|endpoint| !endpoint.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if endpoints.is_empty() {
        return Err(ContactError::InvalidArgument(
            "missing endpoint; run under oms or pass --endpoint".to_owned(),
        ));
    }
    let token = load_token(args)?;
    let mut config = ClientConfig::with_endpoints(endpoints, token.as_str());
    config.allow_insecure_http = args.allow_insecure_http;
    let client = OMachineClient::new(config)
        .map_err(|error| ContactError::Transport(format!("build O-Machine client: {error}")))?;
    let raw_source = args
        .source_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("ext:contact");
    let source_id = SourceId::new(raw_source)
        .map_err(|error| ContactError::InvalidArgument(format!("invalid source ID: {error}")))?;
    Ok(ResolvedLaunch {
        client,
        source: Source::new(source_id, "extension"),
        data_dir: args.data_dir.clone().unwrap_or_else(default_data_dir),
    })
}

fn load_token(args: &ServeArgs) -> Result<Zeroizing<String>, ContactError> {
    if let Some(path) = &args.token_file {
        let (token, permissive) = host::fs::read_secret_token_file(path, MAX_TOKEN_FILE_BYTES)
            .map_err(|error| {
                ContactError::InvalidArgument(format!(
                    "read token file '{}': {error}",
                    path.display()
                ))
            })?;
        if permissive {
            warn!(path = %path.display(), "token file has permissive permissions; expected 0600 or 0400");
        }
        return Ok(token);
    }
    args.token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| Zeroizing::new(token.to_owned()))
        .ok_or_else(|| {
            ContactError::InvalidArgument("missing bearer token; pass --token-file".to_owned())
        })
}
