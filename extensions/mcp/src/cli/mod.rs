// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Standalone companion CLI (`om-mcp`) automatically dispatched by `om mcp ...` or runnable
//! directly with `--endpoint` / `--token`:
//! `om mcp { status | list | inspect | add | update | export | import | remove | enable | disable | reconnect | auth | logout | pin-accept }`.

pub mod ui;

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use host::theme::{accent, muted, success_badge, warning_badge};
use proto::capability::{AgentExposure, CapabilityEffect};
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use zeroize::Zeroize as _;

use crate::cli::ui::{
    format_mcp_state, print_json, print_mcp_server_detail, print_mcp_servers_table,
    print_mcp_status,
};
use crate::client::McpControlClient as _;
use crate::contract::{
    McpAuthBeginRequest, McpAuthCompleteRequest, McpError, McpExportFormat, McpExportRequest,
    McpOAuthPatch, McpOAuthSpec, McpPinPolicy, McpSecretUpdate, McpServerPatchRequest,
    McpServerSpec, McpServerState, McpServerSummary, McpTransportPatch, McpTransportSpec,
    PatchValue, Result, parse_import_manifest, validate_secret_update, validate_server_spec,
};
use crate::env::{detect_color_mode, is_json_env_set};

const MAX_LOOPBACK_REQUEST_BYTES: usize = 16 * 1024;
const MAX_SECRET_INPUT_BYTES: usize = 64 * 1024;
const DEFAULT_MANUAL_REDIRECT_URI: &str = "http://127.0.0.1:18765/callback";

/// Top-level CLI parser for `om-mcp` (invoked directly or via `om mcp ...`).
#[derive(Debug, Parser)]
#[command(
    name = "om-mcp",
    version,
    about = "Manage hot-reloadable MCP servers & headless OAuth 2.1 on O-Machine"
)]
pub struct McpCli {
    /// Shared O-Machine target connection flags (`--endpoint`, `--token`, `--machine-id`, `--json`).
    #[command(flatten)]
    pub target: ExtensionCliTarget,
    /// MCP action to execute.
    #[command(subcommand)]
    pub command: McpCommand,
}

/// Subcommands under `om mcp` / `om-mcp`.
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Show fleet-wide MCP adapter status, active defaults, and actionable server alerts.
    Status,
    /// List configured MCP servers and live connection states.
    List,
    /// Inspect full redacted configuration, mounted tools, logs, and stderr tail for an MCP server.
    Inspect(McpNameArgs),
    /// Hot-add or replace a `stdio` or Streamable HTTP MCP server without restarting `oms`.
    Add(Box<McpAddArgs>),
    /// Partially update an existing MCP server spec and/or secrets while preserving omitted fields.
    Update(Box<McpUpdateArgs>),
    /// Export strictly redacted MCP server definitions (`mcp-servers-json`, `native-json`, or `toml`).
    Export(McpExportArgs),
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

impl From<ExposureArg> for AgentExposure {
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
#[allow(clippy::struct_excessive_bools)]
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
    /// Read one secret `stdio` env var value for `KEY` from `stdin` (avoids process argv exposure).
    #[arg(long = "secret-env-stdin", value_name = "KEY")]
    pub secret_env_stdin: Option<String>,
    /// Read secret `stdio` env var value(s) from files (`KEY=PATH`; repeatable).
    #[arg(long = "secret-env-file", value_name = "KEY=PATH")]
    pub secret_env_files: Vec<String>,
    /// Non-secret HTTP header (`Name: Value` or `Name=Value`, supports `"${ENV_VAR}"`; repeatable).
    #[arg(long = "header")]
    pub headers: Vec<String>,
    /// Secret HTTP header stored strictly in host `0600` `SecretStore` (`Name: Value`; repeatable).
    #[arg(long = "secret-header")]
    pub secret_headers: Vec<String>,
    /// Read one secret HTTP header value for `NAME` from `stdin` (avoids process argv exposure).
    #[arg(long = "secret-header-stdin", value_name = "NAME")]
    pub secret_header_stdin: Option<String>,
    /// Read secret HTTP header value(s) from files (`NAME=PATH`; repeatable).
    #[arg(long = "secret-header-file", value_name = "NAME=PATH")]
    pub secret_header_files: Vec<String>,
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
    /// Disable automatic mounting of SEP-2640 skills advertised by this server.
    #[arg(long = "no-skills")]
    pub no_skills: bool,
    /// Allow only specific raw SEP-2640 skill name(s) (repeatable).
    #[arg(long = "allow-skill")]
    pub allow_skills: Vec<String>,
    /// Exclude specific raw SEP-2640 skill name(s) (repeatable; overrides `--allow-skill`).
    #[arg(long = "deny-skill")]
    pub deny_skills: Vec<String>,
    /// Anti-rug-pull manifest pinning policy (`warn`, `strict`, or `off`; defaults to `warn`).
    #[arg(long, value_enum, default_value_t = PinPolicyArg::Warn)]
    pub pin_policy: PinPolicyArg,
    /// Optional hard per-tool-call timeout ceiling in seconds.
    #[arg(long)]
    pub request_timeout_secs: Option<u64>,
    /// Override per-tool `CapabilityEffect` (`RAW_TOOL=read_only|deferrable|immediate|<json>`; repeatable).
    #[arg(long = "tool-effect", value_name = "TOOL=SPEC")]
    pub tool_effects: Vec<String>,
    /// Optional pre-registered OAuth 2.1 `client_id`.
    #[arg(long)]
    pub oauth_client_id: Option<String>,
    /// Optional pre-registered OAuth 2.1 `client_secret` (stored strictly in host `0600` `SecretStore`).
    #[arg(long, conflicts_with = "oauth_client_secret_stdin")]
    pub oauth_client_secret: Option<String>,
    /// Read pre-registered OAuth 2.1 `client_secret` from `stdin` (avoids process argv exposure).
    #[arg(long, conflicts_with = "oauth_client_secret")]
    pub oauth_client_secret_stdin: bool,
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

impl Drop for McpAddArgs {
    fn drop(&mut self) {
        for item in &mut self.secret_env {
            item.zeroize();
        }
        for item in &mut self.secret_headers {
            item.zeroize();
        }
        if let Some(secret) = self.oauth_client_secret.as_mut() {
            secret.zeroize();
        }
    }
}

impl fmt::Debug for McpAddArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpAddArgs")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("command", &self.command)
            .field("secret_env_count", &self.secret_env.len())
            .field("secret_env_stdin", &self.secret_env_stdin)
            .field("secret_env_file_count", &self.secret_env_files.len())
            .field("secret_header_count", &self.secret_headers.len())
            .field("secret_header_stdin", &self.secret_header_stdin)
            .field("secret_header_file_count", &self.secret_header_files.len())
            .field(
                "has_oauth_client_secret",
                &(self.oauth_client_secret.is_some() || self.oauth_client_secret_stdin),
            )
            .finish_non_exhaustive()
    }
}

/// CLI selector for `om mcp export --format`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormatArg {
    /// Standard `{ "mcpServers": { ... } }` JSON compatible with Claude Desktop / Cursor / Windsurf.
    #[default]
    McpServersJson,
    /// Native O-Machine `{ "servers": [ ... ] }` JSON format.
    NativeJson,
    /// Native O-Machine `[[servers]]` TOML format.
    Toml,
}

impl From<ExportFormatArg> for McpExportFormat {
    fn from(value: ExportFormatArg) -> Self {
        match value {
            ExportFormatArg::McpServersJson => Self::McpServersJson,
            ExportFormatArg::NativeJson => Self::NativeJson,
            ExportFormatArg::Toml => Self::Toml,
        }
    }
}

/// Arguments for `om mcp export`.
#[derive(Debug, Args)]
pub struct McpExportArgs {
    /// Export format (`mcp-servers-json`, `native-json`, or `toml`).
    #[arg(long, value_enum, default_value_t = ExportFormatArg::McpServersJson)]
    pub format: ExportFormatArg,
    /// Export only specific server name(s) (repeatable; defaults to all enabled servers).
    #[arg(long = "server")]
    pub servers: Vec<String>,
    /// Include disabled servers when exporting all configured servers.
    #[arg(long)]
    pub include_disabled: bool,
    /// Write exported manifest to a local file instead of printing to `stdout`.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

/// Arguments for `om mcp update` (partial update over `mcp.patch`).
#[derive(Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct McpUpdateArgs {
    /// Existing MCP server identifier to update.
    pub name: String,
    /// Enable the server.
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Disable the server without deleting its config or secrets.
    #[arg(long, conflicts_with = "enable")]
    pub disable: bool,
    /// Update Stage-1 agent exposure tier (`bot`, `foreground`, or `both`).
    #[arg(long, value_enum)]
    pub exposure: Option<ExposureArg>,
    /// Update anti-rug-pull manifest pinning policy (`warn`, `strict`, or `off`).
    #[arg(long, value_enum)]
    pub pin_policy: Option<PinPolicyArg>,
    /// Set explicit per-tool-call timeout ceiling in seconds.
    #[arg(long, conflicts_with = "clear_request_timeout")]
    pub request_timeout_secs: Option<u64>,
    /// Clear explicit per-tool-call timeout ceiling back to global default / sliding heartbeat.
    #[arg(long, conflicts_with = "request_timeout_secs")]
    pub clear_request_timeout: bool,
    /// Upsert per-tool `CapabilityEffect` override (`RAW_TOOL=read_only|deferrable|immediate|<json>`; repeatable).
    #[arg(
        long = "tool-effect",
        value_name = "TOOL=SPEC",
        conflicts_with = "clear_tool_effects"
    )]
    pub tool_effects: Vec<String>,
    /// Remove explicit per-tool `CapabilityEffect` override for raw MCP tool name (repeatable).
    #[arg(long = "unset-tool-effect", conflicts_with = "clear_tool_effects")]
    pub unset_tool_effects: Vec<String>,
    /// Clear all explicit per-tool `CapabilityEffect` overrides back to automatic detection.
    #[arg(long, conflicts_with_all = ["tool_effects", "unset_tool_effects"])]
    pub clear_tool_effects: bool,
    /// Set explicit Foreground `Zone 0B` claim override.
    #[arg(long, conflicts_with = "clear_claim")]
    pub claim: Option<String>,
    /// Clear explicit Foreground `Zone 0B` claim override.
    #[arg(long, conflicts_with = "claim")]
    pub clear_claim: bool,
    /// Set explicit Bot `Zone B0C` instructions override.
    #[arg(long, conflicts_with = "clear_instructions")]
    pub instructions: Option<String>,
    /// Clear explicit Bot `Zone B0C` instructions override.
    #[arg(long, conflicts_with = "instructions")]
    pub clear_instructions: bool,
    /// Replace `allow_tools` allowlist (repeatable).
    #[arg(long = "allow-tool", conflicts_with = "clear_allow_tools")]
    pub allow_tools: Vec<String>,
    /// Clear `allow_tools` allowlist (allow all non-denied tools).
    #[arg(long, conflicts_with = "allow_tools")]
    pub clear_allow_tools: bool,
    /// Replace `deny_tools` denylist (repeatable).
    #[arg(long = "deny-tool", conflicts_with = "clear_deny_tools")]
    pub deny_tools: Vec<String>,
    /// Clear `deny_tools` denylist.
    #[arg(long, conflicts_with = "deny_tools")]
    pub clear_deny_tools: bool,
    /// Enable automatic mounting of SEP-2640 remote skills.
    #[arg(long, conflicts_with = "no_skills")]
    pub mount_skills: bool,
    /// Disable automatic mounting of SEP-2640 remote skills.
    #[arg(long, conflicts_with = "mount_skills")]
    pub no_skills: bool,
    /// Replace `allow_skills` allowlist (repeatable).
    #[arg(long = "allow-skill", conflicts_with = "clear_allow_skills")]
    pub allow_skills: Vec<String>,
    /// Clear `allow_skills` allowlist.
    #[arg(long, conflicts_with = "allow_skills")]
    pub clear_allow_skills: bool,
    /// Replace `deny_skills` denylist (repeatable).
    #[arg(long = "deny-skill", conflicts_with = "clear_deny_skills")]
    pub deny_skills: Vec<String>,
    /// Clear `deny_skills` denylist.
    #[arg(long, conflicts_with = "deny_skills")]
    pub clear_deny_skills: bool,
    /// Update Streamable HTTP endpoint URL (for `http` servers).
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// Update `stdio` executable command (for `stdio` servers).
    #[arg(long, conflicts_with = "url")]
    pub command: Option<String>,
    /// Replace positional `stdio` command arguments (repeatable).
    #[arg(
        long = "arg",
        allow_hyphen_values = true,
        conflicts_with = "clear_args"
    )]
    pub args: Vec<String>,
    /// Clear positional `stdio` command arguments.
    #[arg(long, conflicts_with = "args")]
    pub clear_args: bool,
    /// Update `stdio` working directory.
    #[arg(long, conflicts_with = "clear_cwd")]
    pub cwd: Option<String>,
    /// Clear `stdio` working directory override back to default workspace dir.
    #[arg(long, conflicts_with = "cwd")]
    pub clear_cwd: bool,
    /// Upsert non-secret `stdio` env var (`KEY=VALUE`; repeatable).
    #[arg(long = "env")]
    pub env: Vec<String>,
    /// Remove non-secret `stdio` env var key (repeatable).
    #[arg(long = "unset-env")]
    pub unset_env: Vec<String>,
    /// Upsert secret `stdio` env var in host `0600` vault (`KEY=VALUE`; repeatable).
    #[arg(long = "secret-env")]
    pub secret_env: Vec<String>,
    /// Read one secret `stdio` env var value for `KEY` from `stdin`.
    #[arg(long = "secret-env-stdin", value_name = "KEY")]
    pub secret_env_stdin: Option<String>,
    /// Read secret `stdio` env var value(s) from files (`KEY=PATH`; repeatable).
    #[arg(long = "secret-env-file", value_name = "KEY=PATH")]
    pub secret_env_files: Vec<String>,
    /// Remove secret `stdio` env var key from host `0600` vault (repeatable).
    #[arg(long = "unset-secret-env")]
    pub unset_secret_env: Vec<String>,
    /// Upsert non-secret HTTP header (`Name: Value`; repeatable).
    #[arg(long = "header")]
    pub headers: Vec<String>,
    /// Remove non-secret HTTP header name (repeatable).
    #[arg(long = "unset-header")]
    pub unset_headers: Vec<String>,
    /// Upsert secret HTTP header in host `0600` vault (`Name: Value`; repeatable).
    #[arg(long = "secret-header")]
    pub secret_headers: Vec<String>,
    /// Read one secret HTTP header value for `NAME` from `stdin`.
    #[arg(long = "secret-header-stdin", value_name = "NAME")]
    pub secret_header_stdin: Option<String>,
    /// Read secret HTTP header value(s) from files (`NAME=PATH`; repeatable).
    #[arg(long = "secret-header-file", value_name = "NAME=PATH")]
    pub secret_header_files: Vec<String>,
    /// Remove secret HTTP header name from host `0600` vault (repeatable).
    #[arg(long = "unset-secret-header")]
    pub unset_secret_headers: Vec<String>,
    /// Update OAuth 2.1 `client_id` (for `http` servers).
    #[arg(long, conflicts_with = "clear_oauth_client_id")]
    pub oauth_client_id: Option<String>,
    /// Clear OAuth 2.1 `client_id`.
    #[arg(long, conflicts_with = "oauth_client_id")]
    pub clear_oauth_client_id: bool,
    /// Update OAuth 2.1 `client_secret` in host `0600` vault.
    #[arg(
        long,
        conflicts_with_all = ["oauth_client_secret_stdin", "clear_oauth_client_secret"]
    )]
    pub oauth_client_secret: Option<String>,
    /// Read OAuth 2.1 `client_secret` from `stdin`.
    #[arg(
        long,
        conflicts_with_all = ["oauth_client_secret", "clear_oauth_client_secret"]
    )]
    pub oauth_client_secret_stdin: bool,
    /// Clear stored OAuth 2.1 `client_secret` from host `0600` vault.
    #[arg(
        long,
        conflicts_with_all = ["oauth_client_secret", "oauth_client_secret_stdin"]
    )]
    pub clear_oauth_client_secret: bool,
    /// Update HTTPS Client ID Metadata Document URL (CIMD).
    #[arg(long, conflicts_with = "clear_oauth_metadata_url")]
    pub oauth_metadata_url: Option<String>,
    /// Clear OAuth 2.1 `client_metadata_url`.
    #[arg(long, conflicts_with = "oauth_metadata_url")]
    pub clear_oauth_metadata_url: bool,
    /// Replace explicit OAuth 2.1 scopes (repeatable).
    #[arg(long = "oauth-scope", conflicts_with = "clear_oauth_scopes")]
    pub oauth_scopes: Vec<String>,
    /// Clear explicit OAuth 2.1 scopes back to reactive selection.
    #[arg(long, conflicts_with = "oauth_scopes")]
    pub clear_oauth_scopes: bool,
    /// Set whether OAuth callbacks may omit RFC 9207 `iss`.
    #[arg(long)]
    pub oauth_allow_missing_issuer: Option<bool>,
    /// Clear the entire `oauth` override block back to reactive defaults.
    #[arg(long)]
    pub clear_oauth: bool,
    /// Set whether OAuth metadata discovery may resolve to private RFC 1918 LAN addresses.
    #[arg(long)]
    pub allow_private_oauth: Option<bool>,
}

impl Drop for McpUpdateArgs {
    fn drop(&mut self) {
        for item in &mut self.secret_env {
            item.zeroize();
        }
        for item in &mut self.secret_headers {
            item.zeroize();
        }
        if let Some(secret) = self.oauth_client_secret.as_mut() {
            secret.zeroize();
        }
    }
}

impl fmt::Debug for McpUpdateArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpUpdateArgs")
            .field("name", &self.name)
            .field("enable", &self.enable)
            .field("disable", &self.disable)
            .field("url", &self.url)
            .field("command", &self.command)
            .field("secret_env_count", &self.secret_env.len())
            .field("unset_secret_env", &self.unset_secret_env)
            .field("secret_header_count", &self.secret_headers.len())
            .field("unset_secret_headers", &self.unset_secret_headers)
            .field(
                "has_oauth_client_secret",
                &(self.oauth_client_secret.is_some() || self.oauth_client_secret_stdin),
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

/// Executes a parsed [`McpCli`] command tree.
pub async fn dispatch(cli: McpCli) -> Result<()> {
    let json_out = cli.target.is_json(is_json_env_set());
    let client = cli
        .target
        .build_client()
        .map_err(McpError::InvalidArgument)?;
    run_command(&client, cli.command, json_out).await
}

async fn run_command(client: &OMachineClient, cmd: McpCommand, json_out: bool) -> Result<()> {
    match cmd {
        McpCommand::Status => {
            let report = client.mcp_status().await.map_err(map_gw)?;
            if json_out {
                print_json(&report)?;
            } else {
                print_mcp_status(&report);
            }
        }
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
        McpCommand::Update(args) => run_mcp_update(client, &args, json_out).await?,
        McpCommand::Export(args) => run_mcp_export(client, &args, json_out).await?,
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
    validate_secret_update(&secrets)?;
    let res = client.mcp_put(&spec, &secrets).await.map_err(map_gw)?;
    if json_out {
        print_json(&res)?;
        return Ok(());
    }
    let verb = if res.created { "Added" } else { "Updated" };
    emit_server_mutation(verb, &res.server, false)
}

async fn run_mcp_update(
    client: &OMachineClient,
    args: &McpUpdateArgs,
    json_out: bool,
) -> Result<()> {
    let patch = build_patch_from_update(args)?;
    if patch.is_noop() {
        return Err(McpError::InvalidArgument(
            "no fields specified to update; pass at least one flag (see `om mcp update --help`)"
                .to_owned(),
        ));
    }
    validate_secret_update(&patch.secrets)?;
    let server = client.mcp_patch(&patch).await.map_err(map_gw)?;
    emit_server_mutation("Updated", &server, json_out)
}

async fn run_mcp_export(
    client: &OMachineClient,
    args: &McpExportArgs,
    json_out: bool,
) -> Result<()> {
    let req = McpExportRequest {
        format: args.format.into(),
        names: args.servers.clone(),
        include_disabled: args.include_disabled,
    };
    let res = client.mcp_export(&req).await.map_err(map_gw)?;
    if let Some(out_path) = &args.out {
        tokio::fs::write(out_path, res.content.as_bytes())
            .await
            .map_err(|err| {
                McpError::InvalidArgument(format!(
                    "failed writing exported manifest to '{}': {err}",
                    out_path.display()
                ))
            })?;
        if json_out {
            print_json(&json!({
                "format": res.format,
                "server_count": res.server_count,
                "out": out_path.display().to_string(),
            }))?;
        } else {
            let mode = detect_color_mode();
            println!(
                "{}",
                success_badge(
                    &format!(
                        "Exported {} MCP server(s) to {} (secrets redacted).",
                        res.server_count,
                        out_path.display()
                    ),
                    mode
                )
            );
        }
    } else if json_out {
        print_json(&res)?;
    } else {
        println!("{}", res.content);
    }
    Ok(())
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
    ensure_single_stdin_secret(
        args.secret_env_stdin.is_some(),
        args.secret_header_stdin.is_some(),
        args.oauth_client_secret_stdin,
    )?;

    let (transport, secrets) = match (&args.url, &args.command) {
        (Some(url), None) => build_http_transport_from_add(url, args)?,
        (None, Some(command)) => build_stdio_transport_from_add(command, args)?,
        _ => {
            return Err(McpError::InvalidArgument(
                "mcp add requires exactly one of --url <http-url> or --command <binary>".to_owned(),
            ));
        }
    };

    let tool_effects = parse_tool_effects_map(&args.tool_effects)?;
    let spec = McpServerSpec {
        name: args.name.clone(),
        enabled: !args.disabled,
        transport,
        exposure: args.exposure.into(),
        claim: args.claim.clone(),
        instructions: args.instructions.clone(),
        allow_tools: args.allow_tools.clone(),
        deny_tools: args.deny_tools.clone(),
        mount_skills: !args.no_skills,
        allow_skills: args.allow_skills.clone(),
        deny_skills: args.deny_skills.clone(),
        pin_policy: args.pin_policy.into(),
        request_timeout_secs: args.request_timeout_secs,
        tool_effects,
    };
    Ok((spec, secrets))
}

fn build_http_transport_from_add(
    url: &str,
    args: &McpAddArgs,
) -> Result<(McpTransportSpec, McpSecretUpdate)> {
    if !args.args.is_empty() || !args.trailing_args.is_empty() {
        return Err(McpError::InvalidArgument(
            "--arg / trailing command arguments cannot be used with --url".to_owned(),
        ));
    }
    if !args.secret_env.is_empty()
        || args.secret_env_stdin.is_some()
        || !args.secret_env_files.is_empty()
    {
        return Err(McpError::InvalidArgument(
            "--secret-env* flags apply only to --command (stdio) servers".to_owned(),
        ));
    }
    let mut secrets = McpSecretUpdate::default();
    let headers = parse_kv_pairs(&args.headers, ':', "header")?;
    let secret_headers = collect_secret_map(
        &args.secret_headers,
        args.secret_header_stdin.as_deref(),
        &args.secret_header_files,
        ':',
        "secret-header",
    )?;
    if !secret_headers.is_empty() {
        secrets.secret_headers = Some(secret_headers);
    }
    if let Some(secret) = &args.oauth_client_secret {
        secrets.oauth_client_secret = Some(Some(secret.clone()));
    } else if args.oauth_client_secret_stdin {
        secrets.oauth_client_secret = Some(Some(read_secret_from_stdin("oauth-client-secret")?));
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
    Ok((
        McpTransportSpec::Http {
            url: url.to_owned(),
            headers,
            oauth,
            allow_private_oauth_addresses: args.allow_private_oauth,
        },
        secrets,
    ))
}

fn build_stdio_transport_from_add(
    command: &str,
    args: &McpAddArgs,
) -> Result<(McpTransportSpec, McpSecretUpdate)> {
    if !args.secret_headers.is_empty()
        || args.secret_header_stdin.is_some()
        || !args.secret_header_files.is_empty()
        || args.oauth_client_secret.is_some()
        || args.oauth_client_secret_stdin
    {
        return Err(McpError::InvalidArgument(
            "--secret-header* / --oauth-* flags apply only to --url (http) servers".to_owned(),
        ));
    }
    let mut secrets = McpSecretUpdate::default();
    let env = parse_kv_pairs(&args.env, '=', "env")?;
    let secret_env = collect_secret_map(
        &args.secret_env,
        args.secret_env_stdin.as_deref(),
        &args.secret_env_files,
        '=',
        "secret-env",
    )?;
    if !secret_env.is_empty() {
        secrets.secret_env = Some(secret_env);
    }
    let mut cmd_args = args.args.clone();
    cmd_args.extend(args.trailing_args.iter().cloned());
    Ok((
        McpTransportSpec::Stdio {
            command: command.to_owned(),
            args: cmd_args,
            cwd: args.cwd.clone(),
            env,
        },
        secrets,
    ))
}

/// Converts parsed [`McpUpdateArgs`] flags into a partial [`McpServerPatchRequest`].
pub fn build_patch_from_update(args: &McpUpdateArgs) -> Result<McpServerPatchRequest> {
    ensure_single_stdin_secret(
        args.secret_env_stdin.is_some(),
        args.secret_header_stdin.is_some(),
        args.oauth_client_secret_stdin,
    )?;

    let transport = build_transport_patch_from_update(args)?;
    let secrets = build_secrets_from_update(args)?;
    let tool_effects = parse_tool_effects_map(&args.tool_effects)?;

    Ok(McpServerPatchRequest {
        name: args.name.clone(),
        enabled: if args.enable {
            Some(true)
        } else if args.disable {
            Some(false)
        } else {
            None
        },
        transport,
        exposure: args.exposure.map(Into::into),
        claim: patch_opt(args.claim.as_ref(), args.clear_claim),
        instructions: patch_opt(args.instructions.as_ref(), args.clear_instructions),
        allow_tools: patch_vec(&args.allow_tools, args.clear_allow_tools),
        deny_tools: patch_vec(&args.deny_tools, args.clear_deny_tools),
        mount_skills: if args.mount_skills {
            Some(true)
        } else if args.no_skills {
            Some(false)
        } else {
            None
        },
        allow_skills: patch_vec(&args.allow_skills, args.clear_allow_skills),
        deny_skills: patch_vec(&args.deny_skills, args.clear_deny_skills),
        pin_policy: args.pin_policy.map(Into::into),
        request_timeout_secs: patch_opt(
            args.request_timeout_secs.as_ref(),
            args.clear_request_timeout,
        ),
        tool_effects,
        unset_tool_effects: args.unset_tool_effects.clone(),
        clear_tool_effects: args.clear_tool_effects,
        secrets,
    })
}

/// Parses one `--tool-effect <TOOL>=<SPEC>` flag accepting either shorthand
/// (`read_only` / `deferrable` / `immediate`) or a JSON [`CapabilityEffect`] object.
///
/// # Errors
///
/// Returns [`McpError::InvalidArgument`] when the flag omits `=`, has an invalid tool name,
/// fails JSON parsing, or contains an invalid resource pattern.
pub fn parse_tool_effect_arg(raw: &str) -> Result<(String, CapabilityEffect)> {
    let Some((raw_tool, raw_spec)) = raw.split_once('=') else {
        return Err(McpError::InvalidArgument(format!(
            "invalid --tool-effect '{raw}' (expected TOOL=read_only|deferrable|immediate|<json>)"
        )));
    };
    let tool_name = raw_tool.trim();
    if tool_name.is_empty() || tool_name.len() > 128 {
        return Err(McpError::InvalidArgument(format!(
            "invalid --tool-effect tool name '{raw_tool}' (must be 1..=128 characters)"
        )));
    }
    let spec_str = raw_spec.trim();
    let effect = match spec_str {
        "read_only" => CapabilityEffect::read_only(Vec::new()),
        "deferrable" => CapabilityEffect::deferrable(Vec::new(), Vec::new()),
        "immediate" => CapabilityEffect::default(),
        _ => serde_json::from_str::<CapabilityEffect>(spec_str).map_err(|err| {
            McpError::InvalidArgument(format!(
                "invalid --tool-effect spec for '{tool_name}': {err} (expected read_only, deferrable, immediate, or CapabilityEffect JSON)"
            ))
        })?,
    };
    if let Err((field, pattern)) = effect.validate_patterns() {
        return Err(McpError::InvalidArgument(format!(
            "--tool-effect for '{tool_name}' has invalid effect.{field} resource pattern '{pattern}'"
        )));
    }
    Ok((tool_name.to_owned(), effect))
}

fn parse_tool_effects_map(entries: &[String]) -> Result<BTreeMap<String, CapabilityEffect>> {
    let mut map = BTreeMap::new();
    for raw in entries {
        let (name, effect) = parse_tool_effect_arg(raw)?;
        map.insert(name, effect);
    }
    Ok(map)
}

fn build_transport_patch_from_update(args: &McpUpdateArgs) -> Result<Option<McpTransportPatch>> {
    let has_stdio = args.command.is_some()
        || !args.args.is_empty()
        || args.clear_args
        || args.cwd.is_some()
        || args.clear_cwd
        || !args.env.is_empty()
        || !args.unset_env.is_empty();
    let has_oauth_fields = args.oauth_client_id.is_some()
        || args.clear_oauth_client_id
        || args.oauth_metadata_url.is_some()
        || args.clear_oauth_metadata_url
        || !args.oauth_scopes.is_empty()
        || args.clear_oauth_scopes
        || args.oauth_allow_missing_issuer.is_some();
    let has_http = args.url.is_some()
        || !args.headers.is_empty()
        || !args.unset_headers.is_empty()
        || args.clear_oauth
        || has_oauth_fields
        || args.allow_private_oauth.is_some();

    if has_stdio && has_http {
        return Err(McpError::InvalidArgument(
            "cannot mix stdio transport flags (--command/--arg/--cwd/--env) with http transport flags (--url/--header/--oauth-*)"
                .to_owned(),
        ));
    }
    if has_stdio {
        return Ok(Some(McpTransportPatch::Stdio {
            command: args.command.clone(),
            args: patch_vec(&args.args, args.clear_args),
            cwd: patch_opt(args.cwd.as_ref(), args.clear_cwd),
            env: parse_kv_pairs(&args.env, '=', "env")?,
            unset_env: args.unset_env.clone(),
        }));
    }
    if has_http {
        let oauth = if args.clear_oauth {
            PatchValue::Clear
        } else if has_oauth_fields {
            PatchValue::Set(McpOAuthPatch {
                client_id: patch_opt(args.oauth_client_id.as_ref(), args.clear_oauth_client_id),
                client_metadata_url: patch_opt(
                    args.oauth_metadata_url.as_ref(),
                    args.clear_oauth_metadata_url,
                ),
                scopes: patch_vec(&args.oauth_scopes, args.clear_oauth_scopes),
                allow_missing_issuer: args.oauth_allow_missing_issuer,
            })
        } else {
            PatchValue::Unchanged
        };
        return Ok(Some(McpTransportPatch::Http {
            url: args.url.clone(),
            headers: parse_kv_pairs(&args.headers, ':', "header")?,
            unset_headers: args.unset_headers.clone(),
            oauth,
            allow_private_oauth_addresses: args.allow_private_oauth,
        }));
    }
    Ok(None)
}

fn build_secrets_from_update(args: &McpUpdateArgs) -> Result<McpSecretUpdate> {
    let mut secrets = McpSecretUpdate::default();
    secrets.unset_secret_env.clone_from(&args.unset_secret_env);
    secrets
        .unset_secret_headers
        .clone_from(&args.unset_secret_headers);
    let secret_env = collect_secret_map(
        &args.secret_env,
        args.secret_env_stdin.as_deref(),
        &args.secret_env_files,
        '=',
        "secret-env",
    )?;
    if !secret_env.is_empty() {
        secrets.secret_env = Some(secret_env);
    }
    let secret_headers = collect_secret_map(
        &args.secret_headers,
        args.secret_header_stdin.as_deref(),
        &args.secret_header_files,
        ':',
        "secret-header",
    )?;
    if !secret_headers.is_empty() {
        secrets.secret_headers = Some(secret_headers);
    }
    if args.clear_oauth_client_secret {
        secrets.oauth_client_secret = Some(None);
    } else if let Some(secret) = &args.oauth_client_secret {
        secrets.oauth_client_secret = Some(Some(secret.clone()));
    } else if args.oauth_client_secret_stdin {
        secrets.oauth_client_secret = Some(Some(read_secret_from_stdin("oauth-client-secret")?));
    }
    Ok(secrets)
}

fn patch_opt<T: Clone>(value: Option<&T>, clear: bool) -> PatchValue<T> {
    if clear {
        PatchValue::Clear
    } else if let Some(v) = value {
        PatchValue::Set(v.clone())
    } else {
        PatchValue::Unchanged
    }
}

fn patch_vec(values: &[String], clear: bool) -> Option<Vec<String>> {
    if clear {
        Some(Vec::new())
    } else if !values.is_empty() {
        Some(values.to_vec())
    } else {
        None
    }
}

fn ensure_single_stdin_secret(
    env_stdin: bool,
    header_stdin: bool,
    oauth_stdin: bool,
) -> Result<()> {
    let count = usize::from(env_stdin) + usize::from(header_stdin) + usize::from(oauth_stdin);
    if count > 1 {
        return Err(McpError::InvalidArgument(
            "at most one --*-stdin secret flag may be used per command; use --*-file for multiple secrets"
                .to_owned(),
        ));
    }
    Ok(())
}

fn collect_secret_map(
    inline: &[String],
    stdin_key: Option<&str>,
    file_entries: &[String],
    primary_sep: char,
    flag_label: &str,
) -> Result<BTreeMap<String, String>> {
    let mut map = parse_kv_pairs(inline, primary_sep, flag_label)?;
    for entry in file_entries {
        let (key, path) = parse_secret_file_spec(entry, primary_sep, flag_label)?;
        let val = read_secret_from_file(Path::new(&path), &key)?;
        map.insert(key, val);
    }
    if let Some(raw_key) = stdin_key {
        let key = raw_key.trim();
        if key.is_empty() {
            return Err(McpError::InvalidArgument(format!(
                "empty key passed to --{flag_label}-stdin"
            )));
        }
        let val = read_secret_from_stdin(key)?;
        map.insert(key.to_owned(), val);
    }
    Ok(map)
}

fn parse_secret_file_spec(
    entry: &str,
    primary_sep: char,
    flag_label: &str,
) -> Result<(String, String)> {
    let split = entry.split_once('=').or_else(|| {
        (primary_sep == ':')
            .then(|| entry.split_once(':'))
            .flatten()
    });
    let Some((k, p)) = split else {
        return Err(McpError::InvalidArgument(format!(
            "invalid --{flag_label}-file entry '{entry}' (expected KEY=PATH)"
        )));
    };
    let key = k.trim();
    let path = p.trim();
    if key.is_empty() || path.is_empty() {
        return Err(McpError::InvalidArgument(format!(
            "invalid --{flag_label}-file entry '{entry}' (both key and path must be non-empty)"
        )));
    }
    Ok((key.to_owned(), path.to_owned()))
}

fn read_secret_from_stdin(label: &str) -> Result<String> {
    let mut buf = Vec::new();
    let mut limited = io::stdin().take((MAX_SECRET_INPUT_BYTES + 1) as u64);
    limited.read_to_end(&mut buf).map_err(|err| {
        McpError::InvalidArgument(format!("failed reading secret '{label}' from stdin: {err}"))
    })?;
    if buf.len() > MAX_SECRET_INPUT_BYTES {
        buf.zeroize();
        return Err(McpError::InvalidArgument(format!(
            "secret '{label}' from stdin exceeds maximum size of {MAX_SECRET_INPUT_BYTES} bytes"
        )));
    }
    let mut text = String::from_utf8(buf).map_err(|_| {
        McpError::InvalidArgument(format!("secret '{label}' from stdin is not valid UTF-8"))
    })?;
    let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
    text.zeroize();
    if trimmed.is_empty() {
        return Err(McpError::InvalidArgument(format!(
            "secret '{label}' read from stdin is empty"
        )));
    }
    Ok(trimmed)
}

fn read_secret_from_file(path: &Path, label: &str) -> Result<String> {
    let meta = std::fs::metadata(path).map_err(|err| {
        McpError::InvalidArgument(format!(
            "cannot read secret file '{}' for '{label}': {err}",
            path.display()
        ))
    })?;
    if meta.len() > MAX_SECRET_INPUT_BYTES as u64 {
        return Err(McpError::InvalidArgument(format!(
            "secret file '{}' for '{label}' exceeds maximum size of {MAX_SECRET_INPUT_BYTES} bytes",
            path.display()
        )));
    }
    let mut raw = std::fs::read_to_string(path).map_err(|err| {
        McpError::InvalidArgument(format!(
            "cannot read secret file '{}' for '{label}': {err}",
            path.display()
        ))
    })?;
    let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
    raw.zeroize();
    if trimmed.is_empty() {
        return Err(McpError::InvalidArgument(format!(
            "secret file '{}' for '{label}' is empty",
            path.display()
        )));
    }
    Ok(trimmed)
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

fn map_gw(err: sdk::GatewayError) -> McpError {
    match err {
        sdk::GatewayError::InvalidArgument(msg) => McpError::InvalidArgument(msg),
        sdk::GatewayError::NotFound(msg) => {
            let trimmed = msg.strip_prefix("not found: ").unwrap_or(&msg);
            let target = trimmed
                .strip_prefix("MCP server '")
                .and_then(|s| s.strip_suffix("' not found"))
                .unwrap_or(trimmed);
            McpError::NotFound(target.to_owned())
        }
        sdk::GatewayError::Unauthorized(msg) => McpError::AuthRequired(msg),
        sdk::GatewayError::Control { code, message, .. } => match code.as_str() {
            "invalid_argument" => McpError::InvalidArgument(message),
            "not_found" => {
                let target = message
                    .strip_prefix("MCP server '")
                    .and_then(|s| s.strip_suffix("' not found"))
                    .unwrap_or(&message);
                McpError::NotFound(target.to_owned())
            }
            "unauthorized" | "auth_required" => McpError::AuthRequired(message),
            "pin_mismatch" => McpError::PinMismatch(message),
            _ => McpError::Transport(format!("{code}: {message}")),
        },
        other => McpError::Transport(other.to_string()),
    }
}
