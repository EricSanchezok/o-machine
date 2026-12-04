// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone companion CLI (`om-mcp`) automatically dispatched by `om mcp ...` or runnable
//! directly with `--endpoint` / `--token`:
//! `om mcp { list | inspect | add | import | remove | enable | disable | reconnect | auth | logout | pin-accept }`.

pub mod ui;

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufRead as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use gateway::{ClientConfig, OMachineClient};
use host::theme::{accent, muted, success_badge, warning_badge};
use proto::MachineId;
use proto::capability::CapabilityExposure;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use crate::cli::ui::{
    format_mcp_state, print_json, print_mcp_server_detail, print_mcp_servers_table,
};
use crate::client::McpControlClient as _;
use crate::contract::{
    McpAuthBeginRequest, McpAuthCompleteRequest, McpError, McpOAuthSpec, McpPinPolicy,
    McpSecretUpdate, McpServerSpec, McpServerState, McpServerSummary, McpTransportSpec, Result,
    parse_import_manifest, validate_server_spec,
};
use crate::env::{
    OMACHINE_CLI_ENV_ENDPOINT, OMACHINE_CLI_ENV_MACHINE_ID, OMACHINE_CLI_ENV_TOKEN,
    detect_color_mode, is_json_env_set,
};

const MAX_LOOPBACK_REQUEST_BYTES: usize = 16 * 1024;
const DEFAULT_MANUAL_REDIRECT_URI: &str = "http://127.0.0.1:18765/callback";

/// Top-level CLI parser for `om-mcp` (invoked directly or via `om mcp ...`).
#[derive(Parser)]
#[command(
    name = "om-mcp",
    version,
    about = "Manage hot-reloadable MCP servers & headless OAuth 2.1 on O-Machine"
)]
pub struct McpCli {
    /// Target O-Machine HTTP(S) endpoint URL (injected automatically by `om mcp ...`).
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_ENDPOINT)]
    pub endpoint: Option<String>,
    /// Authenticated O-Machine bearer token (injected automatically by `om mcp ...`).
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_TOKEN, hide_env_values = true)]
    pub token: Option<String>,
    /// Optional pinned cryptographic `MachineId` (injected automatically by `om mcp ...`).
    #[arg(long, global = true, env = OMACHINE_CLI_ENV_MACHINE_ID)]
    pub machine_id: Option<String>,
    /// Emit machine-readable JSON output for scripting and automation.
    #[arg(long, global = true)]
    pub json: bool,
    /// MCP action to execute.
    #[command(subcommand)]
    pub command: McpCommand,
}

impl fmt::Debug for McpCli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpCli")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("machine_id", &self.machine_id)
            .field("json", &self.json)
            .field("command", &self.command)
            .finish()
    }
}

/// Subcommands under `om mcp` / `om-mcp`.
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// List configured MCP servers and live connection states.
    List,
    /// Inspect full redacted configuration, mounted tools, and stderr tail for an MCP server.
    Inspect(McpNameArgs),
    /// Hot-add or update a `stdio` or Streamable HTTP MCP server without restarting `oms`.
    Add(Box<McpAddArgs>),
    /// Batch-import MCP servers from a JSON (`mcpServers` or `servers`) or TOML file.
    Import(McpImportArgs),
    /// Stop, unmount, and permanently remove an MCP server and its `0600` credentials.
    Remove(McpNameArgs),
    /// Enable an MCP server and connect immediately.
    Enable(McpNameArgs),
    /// Disable an MCP server and unmount its tools without deleting config or OAuth tokens.
    Disable(McpNameArgs),
    /// Reset circuit-breaker backoff and force an immediate reconnect & tool refresh.
    Reconnect(McpNameArgs),
    /// Run headless OAuth 2.1 authorization via local loopback callback or `--manual` URL paste.
    Auth(McpAuthArgs),
    /// Clear stored `0600` OAuth tokens for an MCP server.
    Logout(McpNameArgs),
    /// Accept a drifted tool manifest SHA-256 under `warn`/`strict` anti-rug-pull pinning.
    PinAccept(McpNameArgs),
}

/// Shared single-server name argument.
#[derive(Debug, Args)]
pub struct McpNameArgs {
    /// MCP server identifier (also its `CapabilityGroup` name).
    pub name: String,
}

/// CLI selector for Stage-1 capability exposure tier.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExposureArg {
    /// Mount on specialist Bots only (recommended default).
    #[default]
    Bot,
    /// Mount on Foreground only.
    Foreground,
    /// Mount on both Foreground and specialist Bots.
    Both,
}

impl From<ExposureArg> for CapabilityExposure {
    fn from(value: ExposureArg) -> Self {
        match value {
            ExposureArg::Bot => Self::Bot,
            ExposureArg::Foreground => Self::Foreground,
            ExposureArg::Both => Self::Both,
        }
    }
}

/// CLI selector for anti-rug-pull manifest pinning policy.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PinPolicyArg {
    /// Pin on first use; warn on changes without blocking tools (default).
    #[default]
    Warn,
    /// Pin on first use; block changed manifests until `om mcp pin-accept`.
    Strict,
    /// Disable manifest change checks for this server.
    Off,
}

impl From<PinPolicyArg> for McpPinPolicy {
    fn from(value: PinPolicyArg) -> Self {
        match value {
            PinPolicyArg::Warn => Self::Warn,
            PinPolicyArg::Strict => Self::Strict,
            PinPolicyArg::Off => Self::Off,
        }
    }
}

/// Arguments for `om mcp add`.
#[derive(Args)]
pub struct McpAddArgs {
    /// Unique server and `CapabilityGroup` name (`1..=30` ASCII `[a-zA-Z0-9_-]`, no `"__"`).
    pub name: String,
    /// Streamable HTTP endpoint URL (mutually exclusive with `--command`).
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Local `stdio` executable command (mutually exclusive with `--url`).
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Positional argument passed to `--command` (repeatable; accepts values starting with `-`).
    #[arg(long = "arg", allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// Optional trailing arguments passed to `--command` after `--` (e.g. `-- -y @pkg`).
    #[arg(last = true, allow_hyphen_values = true)]
    pub trailing_args: Vec<String>,
    /// Working directory for `--command` (defaults to server `workspace/`).
    #[arg(long)]
    pub cwd: Option<String>,
    /// Non-secret `stdio` env var (`KEY=VALUE`, supports `"${ENV_VAR}"` placeholders; repeatable).
    #[arg(long = "env")]
    pub env: Vec<String>,
    /// Secret `stdio` env var stored strictly in host `0600` `SecretStore` (`KEY=VALUE`; repeatable).
    #[arg(long = "secret-env")]
    pub secret_env: Vec<String>,
    /// Non-secret HTTP header (`Name: Value` or `Name=Value`, supports `"${ENV_VAR}"`; repeatable).
    #[arg(long = "header")]
    pub headers: Vec<String>,
    /// Secret HTTP header stored strictly in host `0600` `SecretStore` (`Name: Value`; repeatable).
    #[arg(long = "secret-header")]
    pub secret_headers: Vec<String>,
    /// Stage-1 agent exposure tier (`bot`, `foreground`, or `both`; defaults to `bot`).
    #[arg(long, value_enum, default_value_t = ExposureArg::Bot)]
    pub exposure: ExposureArg,
    /// Optional explicit Foreground `Zone 0B` capability claim summary.
    #[arg(long)]
    pub claim: Option<String>,
    /// Optional explicit Bot `Zone B0C` instructions override.
    #[arg(long)]
    pub instructions: Option<String>,
    /// Allow only specific raw MCP tool name(s) (repeatable).
    #[arg(long = "allow-tool")]
    pub allow_tools: Vec<String>,
    /// Exclude specific raw MCP tool name(s) (repeatable; overrides `--allow-tool`).
    #[arg(long = "deny-tool")]
    pub deny_tools: Vec<String>,
    /// Anti-rug-pull manifest pinning policy (`warn`, `strict`, or `off`; defaults to `warn`).
    #[arg(long, value_enum, default_value_t = PinPolicyArg::Warn)]
    pub pin_policy: PinPolicyArg,
    /// Optional hard per-tool-call timeout ceiling in seconds.
    #[arg(long)]
    pub request_timeout_secs: Option<u64>,
    /// Optional pre-registered OAuth 2.1 `client_id`.
    #[arg(long)]
    pub oauth_client_id: Option<String>,
    /// Optional pre-registered OAuth 2.1 `client_secret` (stored strictly in host `0600` `SecretStore`).
    #[arg(long)]
    pub oauth_client_secret: Option<String>,
    /// Optional HTTPS Client ID Metadata Document URL (CIMD / SEP-991).
    #[arg(long)]
    pub oauth_metadata_url: Option<String>,
    /// Optional explicit OAuth 2.1 scope (repeatable).
    #[arg(long = "oauth-scope")]
    pub oauth_scopes: Vec<String>,
    /// Permit OAuth servers that omit RFC 9207 `iss` on redirect callbacks.
    #[arg(long)]
    pub oauth_allow_missing_issuer: bool,
    /// Allow discovered OAuth metadata hosts to resolve to private RFC 1918 LAN addresses.
    #[arg(long)]
    pub allow_private_oauth: bool,
    /// Save the server in disabled state without connecting immediately.
    #[arg(long)]
    pub disabled: bool,
}

impl fmt::Debug for McpAddArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpAddArgs")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("command", &self.command)
            .field("secret_env_count", &self.secret_env.len())
            .field("secret_header_count", &self.secret_headers.len())
            .field(
                "has_oauth_client_secret",
                &self.oauth_client_secret.is_some(),
            )
            .finish_non_exhaustive()
    }
}

/// Arguments for `om mcp import`.
#[derive(Debug, Args)]
pub struct McpImportArgs {
    /// Path to a JSON (`mcpServers` / `servers`) or TOML (`[[servers]]`) manifest file.
    pub file: PathBuf,
}

/// Arguments for `om mcp auth`.
#[derive(Debug, Args)]
pub struct McpAuthArgs {
    /// Target Streamable HTTP MCP server name.
    pub name: String,
    /// Fixed local loopback callback port (`127.0.0.1:<port>/callback`; defaults to random free port).
    #[arg(long)]
    pub port: Option<u16>,
    /// Manual copy-paste mode for headless SSH terminals without local loopback browser access.
    #[arg(long)]
    pub manual: bool,
    /// Custom redirect URI used with `--manual` (defaults to `http://127.0.0.1:18765/callback`).
    #[arg(long)]
    pub redirect_uri: Option<String>,
    /// Print the authorization URL without attempting to open the local system browser.
    #[arg(long)]
    pub no_browser: bool,
    /// Override OAuth scopes requested for this login (repeatable).
    #[arg(long = "scope")]
    pub scopes: Vec<String>,
}

/// Parses process arguments and runs `om-mcp`.
pub async fn run() -> Result<()> {
    let cli = McpCli::parse();
    dispatch(cli).await
}

/// Executes a parsed [`McpCli`] command tree (shared by [`run`] and tests).
pub async fn dispatch(cli: McpCli) -> Result<()> {
    let json_out = cli.json || is_json_env_set();
    let client = build_client(&cli)?;
    run_command(&client, cli.command, json_out).await
}

fn build_client(cli: &McpCli) -> Result<OMachineClient> {
    let endpoint = cli
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::InvalidArgument(
                "missing --endpoint / OMACHINE_ENDPOINT (invoke via `om mcp ...` or pass --endpoint and --token)"
                    .to_owned(),
            )
        })?;
    let token = cli
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            McpError::InvalidArgument(
                "missing --token / OMACHINE_TOKEN (invoke via `om mcp ...` or pass --endpoint and --token)"
                    .to_owned(),
            )
        })?;

    let mut cfg = ClientConfig::new(endpoint, token);
    if let Some(raw_mid) = cli
        .machine_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mid = MachineId::new(raw_mid)
            .map_err(|err| McpError::InvalidArgument(format!("invalid machine_id: {err}")))?;
        cfg.expected_machine_id = Some(mid);
    }
    OMachineClient::new(cfg).map_err(|err| McpError::Transport(err.to_string()))
}

async fn run_command(client: &OMachineClient, cmd: McpCommand, json_out: bool) -> Result<()> {
    match cmd {
        McpCommand::List => {
            let servers = client.mcp_list().await.map_err(map_gw)?;
            if json_out {
                print_json(&json!({ "servers": servers }))?;
            } else {
                print_mcp_servers_table(&servers);
            }
        }
        McpCommand::Inspect(args) => {
            let detail = client.mcp_get(&args.name).await.map_err(map_gw)?;
            if json_out {
                print_json(&json!({ "server": detail }))?;
            } else {
                print_mcp_server_detail(&detail);
            }
        }
        McpCommand::Add(args) => run_mcp_add(client, &args, json_out).await?,
        McpCommand::Import(args) => run_mcp_import(client, &args, json_out).await?,
        McpCommand::Remove(args) => run_mcp_remove(client, &args.name, json_out).await?,
        McpCommand::Enable(args) => {
            let server = client
                .mcp_set_enabled(&args.name, true)
                .await
                .map_err(map_gw)?;
            emit_server_mutation("Enabled", &server, json_out)?;
        }
        McpCommand::Disable(args) => {
            let server = client
                .mcp_set_enabled(&args.name, false)
                .await
                .map_err(map_gw)?;
            emit_server_mutation("Disabled", &server, json_out)?;
        }
        McpCommand::Reconnect(args) => {
            let server = client.mcp_reconnect(&args.name).await.map_err(map_gw)?;
            emit_server_mutation("Reconnected", &server, json_out)?;
        }
        McpCommand::PinAccept(args) => {
            let server = client.mcp_pin_accept(&args.name).await.map_err(map_gw)?;
            emit_server_mutation("Accepted manifest pin for", &server, json_out)?;
        }
        McpCommand::Logout(args) => run_mcp_logout(client, &args.name, json_out).await?,
        McpCommand::Auth(args) => run_mcp_auth(client, &args, json_out).await?,
    }
    Ok(())
}

async fn run_mcp_remove(client: &OMachineClient, name: &str, json_out: bool) -> Result<()> {
    let res = client.mcp_delete(name).await.map_err(map_gw)?;
    if json_out {
        print_json(&res)?;
    } else {
        let mode = detect_color_mode();
        if res.removed {
            println!(
                "{}",
                success_badge(&format!("Removed MCP server '{}'.", res.name), mode)
            );
        } else {
            println!(
                "{}",
                warning_badge(&format!("MCP server '{}' did not exist.", res.name), mode)
            );
        }
    }
    Ok(())
}

async fn run_mcp_logout(client: &OMachineClient, name: &str, json_out: bool) -> Result<()> {
    let res = client.mcp_auth_revoke(name).await.map_err(map_gw)?;
    if json_out {
        print_json(&res)?;
    } else {
        let mode = detect_color_mode();
        if res.cleared {
            println!(
                "{}",
                success_badge(
                    &format!("Cleared stored OAuth credentials for '{}'.", res.name),
                    mode
                )
            );
        } else {
            println!(
                "{}",
                warning_badge(
                    &format!("No stored OAuth credentials found for '{}'.", res.name),
                    mode
                )
            );
        }
    }
    Ok(())
}

async fn run_mcp_add(client: &OMachineClient, args: &McpAddArgs, json_out: bool) -> Result<()> {
    let (spec, secrets) = build_spec_and_secrets_from_add(args)?;
    validate_server_spec(&spec)?;
    let res = client.mcp_put(&spec, &secrets).await.map_err(map_gw)?;
    if json_out {
        print_json(&res)?;
        return Ok(());
    }
    let verb = if res.created { "Added" } else { "Updated" };
    emit_server_mutation(verb, &res.server, false)
}

async fn run_mcp_import(
    client: &OMachineClient,
    args: &McpImportArgs,
    json_out: bool,
) -> Result<()> {
    let raw = tokio::fs::read_to_string(&args.file).await.map_err(|err| {
        McpError::InvalidArgument(format!(
            "cannot read MCP manifest '{}': {err}",
            args.file.display()
        ))
    })?;
    let entries = parse_import_manifest(&raw)?;
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let put = client
            .mcp_put(&entry.spec, &entry.secrets)
            .await
            .map_err(map_gw)?;
        results.push(put);
    }
    if json_out {
        print_json(&json!({ "imported": results }))?;
    } else {
        let mode = detect_color_mode();
        println!(
            "{}",
            success_badge(&format!("Imported {} MCP server(s).", results.len()), mode)
        );
        let summaries: Vec<_> = results.into_iter().map(|r| r.server).collect();
        print_mcp_servers_table(&summaries);
    }
    Ok(())
}

async fn run_mcp_auth(client: &OMachineClient, args: &McpAuthArgs, json_out: bool) -> Result<()> {
    let mode = detect_color_mode();
    let (listener, redirect_uri) = if args.manual {
        let uri = args
            .redirect_uri
            .clone()
            .unwrap_or_else(|| DEFAULT_MANUAL_REDIRECT_URI.to_owned());
        (None, uri)
    } else {
        let port = args.port.unwrap_or(0);
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|err| {
                McpError::OAuth(format!(
                    "failed to bind local OAuth callback listener on 127.0.0.1:{port}: {err}"
                ))
            })?;
        let bound_port = listener
            .local_addr()
            .map_err(|err| McpError::OAuth(err.to_string()))?
            .port();
        (
            Some(listener),
            format!("http://127.0.0.1:{bound_port}/callback"),
        )
    };

    let begin = client
        .mcp_auth_begin(&McpAuthBeginRequest {
            name: args.name.clone(),
            redirect_uri: redirect_uri.clone(),
            scopes: args.scopes.clone(),
        })
        .await
        .map_err(map_gw)?;

    if !json_out {
        println!(
            "{}",
            accent(
                &format!("Authorize MCP server '{}' in your browser:", args.name),
                mode
            )
        );
        println!("  {}\n", begin.authorize_url);
    }

    let callback_url = if let Some(listener) = listener {
        if !args.no_browser {
            try_open_browser(&begin.authorize_url).await;
        }
        if !json_out {
            println!(
                "{}",
                muted(
                    &format!("Waiting for OAuth callback on {redirect_uri} (Ctrl-C to cancel)..."),
                    mode
                )
            );
        }
        wait_for_loopback_callback(
            listener,
            &redirect_uri,
            Duration::from_secs(begin.expires_in_secs),
        )
        .await?
    } else {
        prompt_manual_callback_url()?
    };

    let completed = client
        .mcp_auth_complete(&McpAuthCompleteRequest {
            name: args.name.clone(),
            auth_id: begin.auth_id,
            callback_url,
        })
        .await
        .map_err(map_gw)?;

    if json_out {
        print_json(&completed)?;
    } else {
        emit_server_mutation("Authorized", &completed.server, false)?;
    }
    Ok(())
}

fn emit_server_mutation(verb: &str, server: &McpServerSummary, json_out: bool) -> Result<()> {
    if json_out {
        print_json(&json!({ "server": server }))?;
        return Ok(());
    }
    let mode = detect_color_mode();
    let state = format_mcp_state(server.state);
    match server.state {
        McpServerState::Ready => {
            println!(
                "{}",
                success_badge(
                    &format!(
                        "{verb} MCP server '{}' (state={state}, tools={}).",
                        server.name, server.tools_count
                    ),
                    mode
                )
            );
        }
        McpServerState::NeedsAuth => {
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "{verb} MCP server '{}' (state=needs_auth). Run: om mcp auth {}",
                        server.name, server.name
                    ),
                    mode
                )
            );
        }
        McpServerState::PinMismatch => {
            println!(
                "{}",
                warning_badge(
                    &format!(
                        "{verb} MCP server '{}' (state=pin_mismatch). Review tools and run: om mcp pin-accept {}",
                        server.name, server.name
                    ),
                    mode
                )
            );
        }
        _ => {
            let err_suffix = server
                .last_error
                .as_deref()
                .map_or_else(String::new, |e| format!(" — {e}"));
            println!(
                "{}",
                accent(
                    &format!(
                        "{verb} MCP server '{}' (state={state}){err_suffix}.",
                        server.name
                    ),
                    mode
                )
            );
        }
    }
    Ok(())
}

fn build_spec_and_secrets_from_add(args: &McpAddArgs) -> Result<(McpServerSpec, McpSecretUpdate)> {
    let mut secrets = McpSecretUpdate::default();
    let transport = match (&args.url, &args.command) {
        (Some(url), None) => {
            if !args.args.is_empty() || !args.trailing_args.is_empty() {
                return Err(McpError::InvalidArgument(
                    "--arg / trailing command arguments cannot be used with --url".to_owned(),
                ));
            }
            let headers = parse_kv_pairs(&args.headers, ':', "header")?;
            if !args.secret_headers.is_empty() {
                secrets.secret_headers =
                    Some(parse_kv_pairs(&args.secret_headers, ':', "secret-header")?);
            }
            if let Some(secret) = &args.oauth_client_secret {
                secrets.oauth_client_secret = Some(Some(secret.clone()));
            }
            let has_oauth = args.oauth_client_id.is_some()
                || args.oauth_metadata_url.is_some()
                || !args.oauth_scopes.is_empty()
                || args.oauth_allow_missing_issuer;
            let oauth = has_oauth.then(|| McpOAuthSpec {
                client_id: args.oauth_client_id.clone(),
                client_metadata_url: args.oauth_metadata_url.clone(),
                scopes: args.oauth_scopes.clone(),
                allow_missing_issuer: args.oauth_allow_missing_issuer,
            });
            McpTransportSpec::Http {
                url: url.clone(),
                headers,
                oauth,
                allow_private_oauth_addresses: args.allow_private_oauth,
            }
        }
        (None, Some(command)) => {
            let env = parse_kv_pairs(&args.env, '=', "env")?;
            if !args.secret_env.is_empty() {
                secrets.secret_env = Some(parse_kv_pairs(&args.secret_env, '=', "secret-env")?);
            }
            let mut cmd_args = args.args.clone();
            cmd_args.extend(args.trailing_args.iter().cloned());
            McpTransportSpec::Stdio {
                command: command.clone(),
                args: cmd_args,
                cwd: args.cwd.clone(),
                env,
            }
        }
        _ => {
            return Err(McpError::InvalidArgument(
                "mcp add requires exactly one of --url <http-url> or --command <binary>".to_owned(),
            ));
        }
    };

    let spec = McpServerSpec {
        name: args.name.clone(),
        enabled: !args.disabled,
        transport,
        exposure: args.exposure.into(),
        claim: args.claim.clone(),
        instructions: args.instructions.clone(),
        allow_tools: args.allow_tools.clone(),
        deny_tools: args.deny_tools.clone(),
        pin_policy: args.pin_policy.into(),
        request_timeout_secs: args.request_timeout_secs,
    };
    Ok((spec, secrets))
}

fn parse_kv_pairs(
    raw: &[String],
    primary_sep: char,
    flag_label: &str,
) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for item in raw {
        let split = item
            .split_once(primary_sep)
            .or_else(|| (primary_sep == ':').then(|| item.split_once('=')).flatten());
        let Some((k, v)) = split else {
            return Err(McpError::InvalidArgument(format!(
                "invalid --{flag_label} entry '{item}' (expected KEY{primary_sep}VALUE)"
            )));
        };
        let key = k.trim();
        let val = if primary_sep == ':' { v.trim() } else { v };
        if key.is_empty() {
            return Err(McpError::InvalidArgument(format!(
                "empty key in --{flag_label} entry '{item}'"
            )));
        }
        map.insert(key.to_owned(), val.to_owned());
    }
    Ok(map)
}

async fn wait_for_loopback_callback(
    listener: TcpListener,
    redirect_uri: &str,
    timeout: Duration,
) -> Result<String> {
    let base = url::Url::parse(redirect_uri)
        .map_err(|err| McpError::InvalidArgument(format!("invalid redirect_uri: {err}")))?;
    let expected_path = base.path().to_owned();
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(McpError::OAuth(
                "timed out waiting for OAuth callback on local loopback listener".to_owned(),
            ));
        }
        let (mut stream, _) = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Err(McpError::OAuth("cancelled by user".to_owned())),
            accept = tokio::time::timeout(remaining, listener.accept()) => {
                match accept {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(err)) => return Err(McpError::OAuth(err.to_string())),
                    Err(_) => return Err(McpError::OAuth("timed out waiting for OAuth callback".to_owned())),
                }
            }
        };

        let mut buf = vec![0_u8; MAX_LOOPBACK_REQUEST_BYTES];
        let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let Some(first_line) = req_text.lines().next() else {
            continue;
        };
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let target = parts.next().unwrap_or_default();
        if method != "GET" || !target.starts_with(&expected_path) {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            continue;
        }

        let origin = format!(
            "{}://{}{}",
            base.scheme(),
            base.host_str().unwrap_or("127.0.0.1"),
            base.port().map_or_else(String::new, |p| format!(":{p}"))
        );
        let full_callback = format!("{origin}{target}");
        let body = "<!doctype html><html><body><h2>O-Machine MCP authorization received</h2><p>You may close this browser tab and return to your terminal.</p></body></html>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
        return Ok(full_callback);
    }
}

fn prompt_manual_callback_url() -> Result<String> {
    print!("Paste the full redirected callback URL: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|err| McpError::OAuth(format!("failed reading callback URL: {err}")))?;
    let trimmed = line.trim().to_owned();
    if trimmed.is_empty() {
        return Err(McpError::InvalidArgument(
            "empty callback URL pasted".to_owned(),
        ));
    }
    Ok(trimmed)
}

async fn try_open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let launch = tokio::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let launch = tokio::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let launch = tokio::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let launch: io::Result<tokio::process::Child> = Err(io::Error::other("unsupported OS"));

    if let Ok(mut child) = launch {
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

#[allow(clippy::needless_pass_by_value)]
fn map_gw(err: gateway::GatewayError) -> McpError {
    McpError::Transport(err.to_string())
}
