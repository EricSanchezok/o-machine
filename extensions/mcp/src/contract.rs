// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure `serde` Control Plane & `StateStore` contracts, validation, and batch import parsers for
//! O-Machine's MCP adapter.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use proto::capability::{
    AgentExposure, CapabilityEffect, KERNEL_GROUP_NAME, MAX_GROUP_NAME_LEN, is_valid_group_name,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;
use zeroize::Zeroize as _;

use crate::config::McpRuntimeConfig;

/// Registered Control Plane namespace (`mcp.*`) served over Extension Plane Upcall #4.
pub const MCP_CONTROL_NAMESPACE: &str = "mcp";

/// Control Plane action: global MCP fleet status & actionable attention summary (`"mcp.status"`).
pub const CONTROL_STATUS: &str = "status";
/// Control Plane action: live storage/vault/supervisor readiness probe (`"mcp.test_config"`).
pub const CONTROL_TEST_CONFIG: &str = "test_config";
/// Control Plane action: list configured MCP servers (`"mcp.list"`).
pub const CONTROL_LIST: &str = "list";
/// Control Plane action: inspect full redacted details for one MCP server (`"mcp.get"`).
pub const CONTROL_GET: &str = "get";
/// Control Plane action: create or replace an MCP server spec & secrets (`"mcp.put"`).
pub const CONTROL_PUT: &str = "put";
/// Control Plane action: partially update an MCP server spec & secrets (`"mcp.patch"`).
pub const CONTROL_PATCH: &str = "patch";
/// Control Plane action: export redacted server configurations (`"mcp.export"`).
pub const CONTROL_EXPORT: &str = "export";
/// Control Plane action: stop, unmount, and delete an MCP server (`"mcp.delete"`).
pub const CONTROL_DELETE: &str = "delete";
/// Control Plane action: hot-enable or disable an MCP server (`"mcp.set_enabled"`).
pub const CONTROL_SET_ENABLED: &str = "set_enabled";
/// Control Plane action: reset backoff and reconnect an MCP server (`"mcp.reconnect"`).
pub const CONTROL_RECONNECT: &str = "reconnect";
/// Control Plane action: accept a drifted tool/skill manifest pin digest (`"mcp.pin_accept"`).
pub const CONTROL_PIN_ACCEPT: &str = "pin_accept";
/// Control Plane action: begin headless OAuth 2.1 PKCE authorization (`"mcp.auth.begin"`).
pub const CONTROL_AUTH_BEGIN: &str = "auth.begin";
/// Control Plane action: complete headless OAuth 2.1 callback exchange (`"mcp.auth.complete"`).
pub const CONTROL_AUTH_COMPLETE: &str = "auth.complete";
/// Control Plane action: clear stored OAuth credentials (`"mcp.auth.revoke"`).
pub const CONTROL_AUTH_REVOKE: &str = "auth.revoke";

/// Custom Signal emitted when an MCP server record is created, updated, patched, toggled, or deleted.
pub const SIGNAL_SERVER_CHANGED: &str = "mcp.server.changed";
/// Custom Signal emitted when a supervised MCP server transitions operational state.
pub const SIGNAL_SERVER_STATE_CHANGED: &str = "mcp.server.state_changed";
/// Custom Signal emitted when a server's discovered tool/skill catalog or pin status changes.
pub const SIGNAL_CATALOG_CHANGED: &str = "mcp.catalog.changed";

/// Declarative `[config]` key for default anti-rug-pull manifest pinning policy.
pub const CONFIG_KEY_DEFAULT_PIN_POLICY: &str = "default_pin_policy";
/// Declarative `[config]` key for default SEP-2640 remote skill mounting.
pub const CONFIG_KEY_DEFAULT_MOUNT_SKILLS: &str = "default_mount_skills";
/// Declarative `[config]` key for fallback tool request timeout ceiling (`0` = disabled).
pub const CONFIG_KEY_DEFAULT_REQUEST_TIMEOUT_SECS: &str = "default_request_timeout_secs";
/// Declarative `[config]` key for initial MCP handshake timeout in seconds.
pub const CONFIG_KEY_HANDSHAKE_TIMEOUT_SECS: &str = "handshake_timeout_secs";
/// Declarative `[config]` key for consecutive connection failure circuit-breaker threshold.
pub const CONFIG_KEY_CIRCUIT_BREAKER_THRESHOLD: &str = "circuit_breaker_threshold";
/// Declarative `[config]` key for rolling `stdio` child `stderr` line retention cap.
pub const CONFIG_KEY_MAX_STDERR_LINES: &str = "max_stderr_lines";

/// Relative `StateStore` key prefix storing non-secret MCP server definitions (`"server:<name>"`).
///
/// The O-Machine server transparently scopes every extension `state.*` syscall under `ext:mcp:`.
pub const MCP_STATE_PREFIX: &str = "server:";

/// Maximum allowed length of a static `claim` override or auto-synthesized `Zone 0B` claim.
pub const MAX_CLAIM_BYTES: usize = 512;

/// Maximum allowed length of `instructions` injected into Bot `Zone B0C`.
pub const MAX_INSTRUCTIONS_BYTES: usize = 16 * 1024;

/// Maximum allowed `request_timeout_secs` override (`24h`).
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 86_400;

/// Errors raised during MCP contract validation, import parsing, or runtime supervision.
#[derive(Debug, Error)]
pub enum McpError {
    /// Invalid server specification, transport URL, or import document.
    #[error("invalid MCP argument: {0}")]
    InvalidArgument(String),
    /// Requested MCP server does not exist.
    #[error("MCP server '{0}' not found")]
    NotFound(String),
    /// Server requires interactive OAuth authorization before connecting.
    #[error("MCP server '{0}' requires OAuth authorization")]
    AuthRequired(String),
    /// OAuth flow error (discovery, registration, PKCE state/issuer mismatch, token exchange).
    #[error("MCP OAuth error: {0}")]
    OAuth(String),
    /// Strict manifest pin rejected a drifted upstream tool list.
    #[error("MCP server '{0}' tool manifest changed under strict pin policy")]
    PinMismatch(String),
    /// Host `0600` secret/OAuth vault I/O failure.
    #[error("MCP secret vault error: {0}")]
    Vault(String),
    /// Underlying transport or MCP protocol error.
    #[error("MCP transport error: {0}")]
    Transport(String),
}

impl McpError {
    /// Returns a stable machine-readable error code for JSON CLI output and structured diagnostics.
    #[inline]
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::AuthRequired(_) => "auth_required",
            Self::OAuth(_) => "oauth_error",
            Self::PinMismatch(_) => "pin_mismatch",
            Self::Vault(_) => "vault_error",
            Self::Transport(_) => "transport_failed",
        }
    }
}

/// Convenience result alias for [`McpError`].
pub type Result<T> = std::result::Result<T, McpError>;

const fn default_true() -> bool {
    true
}

/// Anti-rug-pull policy governing unexpected changes to an MCP server's discovered tool manifest.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpPinPolicy {
    /// Pin on first use (TOFU); log warnings and mark drift on changes without blocking tools.
    #[default]
    Warn,
    /// Pin on first use (TOFU); block tool mounting on changes until explicit `mcp.pin_accept`.
    Strict,
    /// Disable manifest change detection for this server.
    Off,
}

/// Current anti-rug-pull manifest verification state for a server.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpPinStatus {
    /// No successful tool discovery has completed yet (or `pin_policy == Off`).
    #[default]
    Unpinned,
    /// Current tool manifest matches the recorded SHA-256 digest.
    Pinned,
    /// Tool manifest changed under `Warn` policy (tools remain mounted).
    DriftWarned,
    /// Tool manifest changed under `Strict` policy (tools are unmounted until accepted).
    DriftBlocked,
}

/// Optional OAuth 2.1 client overrides for a remote Streamable HTTP MCP server.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthSpec {
    /// Pre-registered OAuth `client_id` (takes priority over CIMD and Dynamic Client Registration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// HTTPS Client ID Metadata Document URL (SEP-991 / CIMD).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_metadata_url: Option<String>,
    /// Explicit OAuth scopes to request (empty = reactive/automatic scope selection).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Permit OAuth servers that omit RFC 9207 `iss` in authorization callbacks.
    #[serde(default)]
    pub allow_missing_issuer: bool,
}

/// Transport configuration for an MCP server (`stdio` child process or Streamable HTTP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransportSpec {
    /// Local `stdio` child process spawned under a hardened environment & process group.
    Stdio {
        /// Executable binary name or path.
        command: String,
        /// Positional CLI arguments passed to `command`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Optional working directory (relative to server `workspace/` or absolute path).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Non-secret environment variables (supports `"${ENV_VAR}"` placeholder expansion).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// Remote MCP Streamable HTTP endpoint (MCP 2025-11-25 / 2026 single-track).
    Http {
        /// Canonical Streamable HTTP endpoint URL (`http://` or `https://`).
        url: String,
        /// Non-secret custom HTTP headers (supports `"${ENV_VAR}"` placeholder expansion).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        /// Optional OAuth 2.1 configuration (reactive `401` OAuth works even when `None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth: Option<McpOAuthSpec>,
        /// Allow discovered OAuth metadata hosts to resolve to RFC 1918 private LAN addresses.
        #[serde(default)]
        allow_private_oauth_addresses: bool,
    },
}

/// Non-secret declarative specification of one MCP server persisted in `StateStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSpec {
    /// Unique server and `CapabilityGroup` identifier (`1..=30` ASCII `[a-zA-Z0-9_-]`, no `"__"`).
    pub name: String,
    /// Whether this server should actively connect and mount tools.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Transport configuration (`stdio` or Streamable `http`).
    pub transport: McpTransportSpec,
    /// Stage-1 kernel exposure tier (defaults to [`AgentExposure::Bot`]).
    #[serde(default = "AgentExposure::bot")]
    pub exposure: AgentExposure,
    /// Optional explicit Foreground `Zone 0B` capability claim override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    /// Optional explicit Bot `Zone B0C` instructions override (otherwise uses server `instructions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional raw MCP tool name allowlist (empty = allow all non-denied tools).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_tools: Vec<String>,
    /// Optional raw MCP tool name denylist (takes precedence over `allow_tools`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
    /// Whether SEP-2640 skills advertised by this server are mounted as ephemeral remote skills (default `true`).
    #[serde(default = "default_true")]
    pub mount_skills: bool,
    /// Optional raw MCP skill name allowlist (empty = allow all non-denied skills).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_skills: Vec<String>,
    /// Optional raw MCP skill name denylist (takes precedence over `allow_skills`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_skills: Vec<String>,
    /// Anti-rug-pull manifest pinning policy (defaults to [`McpPinPolicy::Warn`]).
    #[serde(default)]
    pub pin_policy: McpPinPolicy,
    /// Optional hard per-tool-call timeout ceiling in seconds (in addition to sliding `Heartbeat`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Optional per-tool [`CapabilityEffect`] overrides keyed by raw upstream MCP tool name.
    ///
    /// Overrides take precedence over MCP `annotations.readOnlyHint` auto-mapping and the
    /// fail-closed [`CapabilityEffect::Immediate`] default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_effects: BTreeMap<String, CapabilityEffect>,
}

/// Write-only secret payload accepted by `mcp.put` and `mcp.patch` and stored strictly in the
/// host `0600` `SecretStore` under namespace `"mcp"`.
///
/// Never persisted in `StateStore`, redacted in [`fmt::Debug`], and zeroized on [`Drop`].
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSecretUpdate {
    /// Optional upsert map of secret `stdio` env vars (`None` preserves existing untouched keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<BTreeMap<String, String>>,
    /// Secret `stdio` env var keys to remove from the host `0600` vault.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_secret_env: Vec<String>,
    /// Optional upsert map of secret HTTP headers (`None` preserves existing untouched keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_headers: Option<BTreeMap<String, String>>,
    /// Secret HTTP header names to remove from the host `0600` vault.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_secret_headers: Vec<String>,
    /// Optional OAuth pre-registered `client_secret` (`None` preserves existing, `Some(None)` clears).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_secret: Option<Option<String>>,
}

impl McpSecretUpdate {
    /// Returns `true` when no secret fields are being modified.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.secret_env.is_none()
            && self.unset_secret_env.is_empty()
            && self.secret_headers.is_none()
            && self.unset_secret_headers.is_empty()
            && self.oauth_client_secret.is_none()
    }
}

impl Drop for McpSecretUpdate {
    fn drop(&mut self) {
        if let Some(env) = self.secret_env.as_mut() {
            for val in env.values_mut() {
                val.zeroize();
            }
        }
        if let Some(headers) = self.secret_headers.as_mut() {
            for val in headers.values_mut() {
                val.zeroize();
            }
        }
        if let Some(Some(secret)) = self.oauth_client_secret.as_mut() {
            secret.zeroize();
        }
    }
}

impl fmt::Debug for McpSecretUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Option<Vec<&str>> = self
            .secret_env
            .as_ref()
            .map(|m| m.keys().map(String::as_str).collect());
        let header_keys: Option<Vec<&str>> = self
            .secret_headers
            .as_ref()
            .map(|m| m.keys().map(String::as_str).collect());
        f.debug_struct("McpSecretUpdate")
            .field("secret_env_keys", &env_keys)
            .field("unset_secret_env", &self.unset_secret_env)
            .field("secret_header_keys", &header_keys)
            .field("unset_secret_headers", &self.unset_secret_headers)
            .field(
                "oauth_client_secret",
                &self
                    .oauth_client_secret
                    .as_ref()
                    .map(|opt| opt.as_ref().map(|_| "[REDACTED]")),
            )
            .finish()
    }
}

/// Live operational state of a supervised MCP server connection.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    /// Server is explicitly disabled.
    Disabled,
    /// Initial connection or handshake in progress.
    #[default]
    Connecting,
    /// Connected, initialized, and tools mounted in `CapabilityRegistry`.
    Ready,
    /// Waiting for headless OAuth authorization (`om mcp auth <name>`).
    NeedsAuth,
    /// Blocked by `Strict` anti-rug-pull policy until `om mcp pin-accept <name>`.
    PinMismatch,
    /// Transient disconnect/error; reconnecting with jittered backoff (keeps group mounted).
    Degraded,
    /// Consecutive rapid failures tripped the circuit breaker (group unmounted until recovery).
    CircuitOpen,
}

/// Summary of one discovered MCP tool (mounted or excluded by `allow_tools`/`deny_tools`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolSummary {
    /// Original tool name advertised by the upstream MCP server.
    pub raw_name: String,
    /// Sanitized O-Machine `CapabilitySpec::name` (`<= 32` chars; empty when not mounted).
    pub capability_name: String,
    /// Encoded remote capability name (`ext_mcp_<group>__<capability_name>`; empty when not mounted).
    pub encoded_name: String,
    /// Concise tool description.
    pub description: String,
    /// Normalized JSON Schema accepted by this tool (for client inspectors and argument previews).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// Whether this tool is currently mounted into O-Machine (`false` when filtered out by policy).
    #[serde(default = "default_true")]
    pub mounted: bool,
    /// Diagnostic explanation when `mounted == false` (e.g. `"denied by deny_tools"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_reason: Option<String>,
    /// Effective [`CapabilityEffect`] resolved from explicit `tool_effects` override, upstream
    /// MCP `annotations.readOnlyHint`, or the fail-closed `Immediate` default.
    #[serde(default)]
    pub effect: CapabilityEffect,
}

/// Bounded upstream MCP `notifications/message` log entry captured for remote diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpLogEntry {
    /// Wall-clock Unix timestamp in milliseconds when the notification was received.
    pub timestamp_ms: i64,
    /// RFC 5424 / MCP logging level label (`"debug"`, `"info"`, `"warning"`, `"error"`, ...).
    pub level: String,
    /// Optional upstream logger identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logger: Option<String>,
    /// Sanitized, length-bounded log message text.
    pub message: String,
}

/// Mount state of one SEP-2640 skill discovered on an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSkillMountStatus {
    /// Integrity-verified, uploaded to `BlobStore`, and published via `SkillsSync`.
    Mounted,
    /// Discovered on the MCP server but blocked by `Strict` anti-rug-pull pinning.
    BlockedByPin,
    /// Skipped due to policy filtering, dynamic manifest, invalid metadata, or integrity failure.
    Skipped,
}

/// Summary of one SEP-2640 skill discovered on an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSkillSummary {
    /// Original skill name advertised in `skills/list`.
    pub raw_name: String,
    /// Mounted O-Machine skill identifier (equals `raw_name` under clean naming).
    pub mounted_name: String,
    /// Upstream `skill://.../SKILL.md` resource URI.
    pub uri: String,
    /// High-level Tier-1 description.
    pub description: String,
    /// Number of content-addressed files declared in this skill.
    pub file_count: usize,
    /// Aggregate raw byte size across all files in this skill.
    pub total_bytes: u64,
    /// Current mount state of this skill.
    pub status: McpSkillMountStatus,
    /// Diagnostic reason when `status == McpSkillMountStatus::Skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

/// Compact operational overview returned by `mcp.list` and mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSummary {
    /// Server and `CapabilityGroup` name.
    pub name: String,
    /// Whether the server is enabled.
    pub enabled: bool,
    /// Transport kind (`"stdio"` or `"http"`).
    pub transport_kind: String,
    /// Human-readable target (`command` or `url`, never including secrets).
    pub target: String,
    /// Stage-1 exposure tier.
    pub exposure: AgentExposure,
    /// Current supervisor state.
    pub state: McpServerState,
    /// Number of currently discovered/mounted tools.
    pub tools_count: usize,
    /// Number of upstream tools excluded by `allow_tools` / `deny_tools`.
    #[serde(default)]
    pub filtered_tools_count: usize,
    /// Number of currently mounted SEP-2640 skills.
    #[serde(default)]
    pub skills_count: usize,
    /// Anti-rug-pull policy.
    pub pin_policy: McpPinPolicy,
    /// Current manifest verification state.
    pub pin_status: McpPinStatus,
    /// Whether stored `0600` OAuth tokens exist for this server.
    pub has_oauth_tokens: bool,
    /// Wall-clock Unix timestamp (ms) when the current live session connected, if active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since_ms: Option<i64>,
    /// Wall-clock Unix timestamp (ms) of the most recent operational state transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition_ms: Option<i64>,
    /// Consecutive failed connection/reconnect attempts since the last healthy session.
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Scheduled wall-clock Unix timestamp (ms) of the next reconnect attempt, when backing off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<i64>,
    /// Most recent diagnostic error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Full redacted inspection record returned by `mcp.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerDetail {
    /// Non-secret server specification.
    pub spec: McpServerSpec,
    /// Live summary snapshot.
    pub summary: McpServerSummary,
    /// Names of secret env vars stored in the `0600` vault (values never returned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env_keys: Vec<String>,
    /// Names of secret HTTP headers stored in the `0600` vault (values never returned).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_header_keys: Vec<String>,
    /// Whether a pre-registered OAuth `client_secret` is stored in the `0600` vault.
    pub has_oauth_client_secret: bool,
    /// Latest computed tool manifest SHA-256 hex digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_manifest_sha256: Option<String>,
    /// Pinned (accepted) tool manifest SHA-256 hex digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_manifest_sha256: Option<String>,
    /// Upstream server implementation name/version reported during `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_info: Option<String>,
    /// Currently discovered/mounted tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolSummary>,
    /// Currently discovered/mounted SEP-2640 skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<McpSkillSummary>,
    /// Rolling diagnostic tail of `stdio` child `stderr` lines (bounded, never secrets).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
    /// Rolling diagnostic tail of upstream MCP `notifications/message` log entries (bounded).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_logs: Vec<McpLogEntry>,
}

/// Fleet-wide operational state counters returned by `mcp.status`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStatusCounts {
    /// Total configured servers.
    pub total: usize,
    /// Servers currently enabled.
    pub enabled: usize,
    /// Servers explicitly disabled.
    pub disabled: usize,
    /// Servers connected and mounted (`ready`).
    pub ready: usize,
    /// Servers establishing initial connection (`connecting`).
    pub connecting: usize,
    /// Servers transiently reconnecting with retained capabilities (`degraded`).
    pub degraded: usize,
    /// Servers blocked waiting for OAuth authorization (`needs_auth`).
    pub needs_auth: usize,
    /// Servers blocked by strict anti-rug-pull manifest pinning (`pin_mismatch`).
    pub pin_mismatch: usize,
    /// Servers with tripped circuit breaker (`circuit_open`).
    pub circuit_open: usize,
}

/// Actionable server alert surfaced in `mcp.status` for client banners and triage cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAttentionItem {
    /// Server identifier requiring attention.
    pub server: String,
    /// Current operational state.
    pub state: McpServerState,
    /// Current manifest pin status.
    pub pin_status: McpPinStatus,
    /// Concise human-readable explanation of why attention is needed.
    pub reason: String,
    /// Recommended remediation command or action hint.
    pub suggested_action: String,
}

/// Global MCP adapter overview returned by `mcp.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStatusReport {
    /// Active declarative `[config]` revision (`0` when running standalone without host config).
    pub config_revision: u64,
    /// Effective global runtime defaults currently applied by `oms-ext-mcp`.
    pub defaults: McpRuntimeConfig,
    /// Breakdown of servers by operational state.
    pub counts: McpStatusCounts,
    /// Aggregate mounted tools across all active servers.
    pub total_tools: usize,
    /// Aggregate tools excluded by `allow_tools`/`deny_tools` across all servers.
    pub total_filtered_tools: usize,
    /// Aggregate mounted SEP-2640 skills across all active servers.
    pub total_skills: usize,
    /// Servers currently needing operator action (`needs_auth`, `pin_mismatch`, `circuit_open`, `degraded`, `drift_warned`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attention: Vec<McpAttentionItem>,
}

/// Live storage, vault, and fleet readiness probe returned by `mcp.test_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfigTestReport {
    /// `true` when declarative config is valid and host `StateStore` + `SecretStore` syscalls succeed.
    pub ok: bool,
    /// Active declarative `[config]` revision (`0` when running standalone).
    pub config_revision: u64,
    /// Whether probing host `StateStore` (`state.scan`) succeeded.
    pub state_store_ok: bool,
    /// Whether probing host `SecretStore` (`secret.list_keys`) succeeded.
    pub secret_store_ok: bool,
    /// Total configured MCP servers.
    pub servers_total: usize,
    /// Number of currently ready MCP servers.
    pub servers_ready: usize,
    /// Number of MCP servers currently surfacing attention warnings.
    pub servers_attention: usize,
    /// Concise diagnostic summary.
    pub message: String,
}

/// RFC 7396 JSON Merge Patch tri-state value for partial updates (`mcp.patch`).
///
/// - Omitted JSON field deserializes as [`PatchValue::Unchanged`] (preserves existing value).
/// - Explicit JSON `null` deserializes as [`PatchValue::Clear`] (resets optional field to `None`).
/// - Explicit JSON value deserializes as [`PatchValue::Set`] (replaces with the new value).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PatchValue<T> {
    /// Field was omitted; preserve existing value.
    #[default]
    Unchanged,
    /// Field was explicitly `null`; clear optional value to `None`.
    Clear,
    /// Field was explicitly provided; set to this value.
    Set(T),
}

impl<T> PatchValue<T> {
    /// Returns `true` when this patch field is [`PatchValue::Unchanged`].
    #[inline]
    #[must_use]
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// Applies this tri-state patch onto an optional target slot.
    pub fn apply_to(&self, target: &mut Option<T>)
    where
        T: Clone,
    {
        match self {
            Self::Unchanged => {}
            Self::Clear => *target = None,
            Self::Set(val) => *target = Some(val.clone()),
        }
    }
}

impl<T: Serialize> Serialize for PatchValue<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Unchanged | Self::Clear => serializer.serialize_none(),
            Self::Set(val) => val.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for PatchValue<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Option::<T>::deserialize(deserializer).map(|opt| match opt {
            None => Self::Clear,
            Some(val) => Self::Set(val),
        })
    }
}

/// Partial update for [`McpOAuthSpec`] fields on a Streamable HTTP MCP server.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpOAuthPatch {
    /// Pre-registered OAuth `client_id` (`null` clears).
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub client_id: PatchValue<String>,
    /// HTTPS Client ID Metadata Document URL (`null` clears).
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub client_metadata_url: PatchValue<String>,
    /// Replacement OAuth scope list (empty array restores reactive scope selection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// Whether to permit OAuth servers that omit RFC 9207 `iss` on callbacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_missing_issuer: Option<bool>,
}

/// Partial update for transport-specific fields on an existing MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransportPatch {
    /// Partial update for a `stdio` MCP server transport.
    Stdio {
        /// Replacement executable binary name or path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// Replacement positional CLI arguments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<String>>,
        /// Working directory override (`null` clears back to default workspace dir).
        #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
        cwd: PatchValue<String>,
        /// Non-secret env vars to insert/update (untouched keys preserved).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        /// Non-secret env var keys to remove.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unset_env: Vec<String>,
    },
    /// Partial update for a Streamable HTTP MCP server transport.
    Http {
        /// Replacement Streamable HTTP endpoint URL.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// Non-secret HTTP headers to insert/update (untouched headers preserved).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        /// Non-secret HTTP header names to remove.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unset_headers: Vec<String>,
        /// Partial OAuth configuration update (`null` clears `oauth` completely).
        #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
        oauth: PatchValue<McpOAuthPatch>,
        /// Toggle allowing private RFC 1918 addresses during OAuth metadata discovery.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_private_oauth_addresses: Option<bool>,
    },
}

/// Request payload for `mcp.patch` (partial update preserving all omitted fields).
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerPatchRequest {
    /// Existing server identifier to patch.
    pub name: String,
    /// Optional enabled toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Optional partial transport update (must match existing transport kind).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransportPatch>,
    /// Optional Stage-1 exposure tier update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<AgentExposure>,
    /// Optional Foreground `Zone 0B` claim override (`null` clears).
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub claim: PatchValue<String>,
    /// Optional Bot `Zone B0C` instructions override (`null` clears).
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub instructions: PatchValue<String>,
    /// Optional replacement `allow_tools` list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    /// Optional replacement `deny_tools` list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    /// Optional SEP-2640 remote skill mounting toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_skills: Option<bool>,
    /// Optional replacement `allow_skills` list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_skills: Option<Vec<String>>,
    /// Optional replacement `deny_skills` list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_skills: Option<Vec<String>>,
    /// Optional anti-rug-pull manifest pinning policy update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_policy: Option<McpPinPolicy>,
    /// Optional hard tool-call timeout override (`null` clears back to global default / sliding heartbeat).
    #[serde(default, skip_serializing_if = "PatchValue::is_unchanged")]
    pub request_timeout_secs: PatchValue<u64>,
    /// Optional per-tool [`CapabilityEffect`] override upserts keyed by raw upstream MCP tool name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_effects: BTreeMap<String, CapabilityEffect>,
    /// Raw upstream MCP tool names whose explicit `tool_effects` overrides should be removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_tool_effects: Vec<String>,
    /// When `true`, clears all explicit `tool_effects` overrides before applying any upserts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_tool_effects: bool,
    /// Optional targeted secret upserts/removals applied atomically in host `SecretStore`.
    #[serde(default, skip_serializing_if = "McpSecretUpdate::is_empty")]
    pub secrets: McpSecretUpdate,
}

impl McpServerPatchRequest {
    /// Returns `true` when no spec or secret field is being modified.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.enabled.is_none()
            && self.transport.is_none()
            && self.exposure.is_none()
            && self.claim.is_unchanged()
            && self.instructions.is_unchanged()
            && self.allow_tools.is_none()
            && self.deny_tools.is_none()
            && self.mount_skills.is_none()
            && self.allow_skills.is_none()
            && self.deny_skills.is_none()
            && self.pin_policy.is_none()
            && self.request_timeout_secs.is_unchanged()
            && self.tool_effects.is_empty()
            && self.unset_tool_effects.is_empty()
            && !self.clear_tool_effects
            && self.secrets.is_empty()
    }
}

impl fmt::Debug for McpServerPatchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerPatchRequest")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("exposure", &self.exposure)
            .field("claim", &self.claim)
            .field("instructions", &self.instructions)
            .field("allow_tools", &self.allow_tools)
            .field("deny_tools", &self.deny_tools)
            .field("mount_skills", &self.mount_skills)
            .field("allow_skills", &self.allow_skills)
            .field("deny_skills", &self.deny_skills)
            .field("pin_policy", &self.pin_policy)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("tool_effects", &self.tool_effects)
            .field("unset_tool_effects", &self.unset_tool_effects)
            .field("clear_tool_effects", &self.clear_tool_effects)
            .field("secrets", &self.secrets)
            .finish()
    }
}

/// Output format for redacted MCP server configuration export (`mcp.export`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExportFormat {
    /// Standard `{ "mcpServers": { ... } }` JSON compatible with Claude Desktop / Cursor / Windsurf.
    #[default]
    McpServersJson,
    /// Native O-Machine `{ "servers": [ ... ] }` JSON format round-trippable via `om mcp import`.
    NativeJson,
    /// Native O-Machine `[[servers]]` TOML format round-trippable via `om mcp import`.
    Toml,
}

/// Request payload for `mcp.export`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpExportRequest {
    /// Desired export serialization format (defaults to [`McpExportFormat::McpServersJson`]).
    #[serde(default)]
    pub format: McpExportFormat,
    /// Optional subset of server names to export (empty exports all configured servers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// Whether disabled servers are included in the exported manifest (default `false`).
    #[serde(default)]
    pub include_disabled: bool,
}

/// Strictly redacted configuration export payload returned by `mcp.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpExportResponse {
    /// Output format produced.
    pub format: McpExportFormat,
    /// Number of server definitions included.
    pub server_count: usize,
    /// Serialized, strictly secret-free manifest text ready to save or import.
    pub content: String,
}

/// Response payload for `mcp.put`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPutResult {
    /// Live summary after applying the hot-reload reconciliation.
    pub server: McpServerSummary,
    /// `true` when this server was newly created rather than updated in place.
    pub created: bool,
}

/// Response payload for `mcp.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpDeleteResult {
    /// Deleted server name.
    pub name: String,
    /// `true` when the server existed and was removed.
    pub removed: bool,
}

/// Request payload for `mcp.auth.begin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthBeginRequest {
    /// Target Streamable HTTP MCP server name.
    pub name: String,
    /// Callback redirect URI (`http://127.0.0.1:<port>/callback` or explicit custom URI).
    pub redirect_uri: String,
    /// Optional explicit scopes overriding server default scopes for this login.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// Response payload for `mcp.auth.begin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthBeginResult {
    /// Server-minted single-use authorization flow correlation ID.
    pub auth_id: String,
    /// Browser authorization URL containing PKCE challenge and CSRF `state`.
    pub authorize_url: String,
    /// Echoed redirect URI bound to this authorization session.
    pub redirect_uri: String,
    /// Time-to-live of the pending server-side PKCE session in seconds.
    pub expires_in_secs: u64,
    /// Scopes requested in the authorization URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// Request payload for `mcp.auth.complete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthCompleteRequest {
    /// Target Streamable HTTP MCP server name.
    pub name: String,
    /// Single-use `auth_id` returned by `mcp.auth.begin`.
    pub auth_id: String,
    /// Full redirected callback URL containing `code`, `state`, and optional RFC 9207 `iss`.
    pub callback_url: String,
}

/// Response payload for `mcp.auth.complete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthCompleteResult {
    /// Live server summary after saving OAuth tokens and reconnecting.
    pub server: McpServerSummary,
}

/// Response payload for `mcp.auth.revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRevokeAuthResult {
    /// Target server name.
    pub name: String,
    /// `true` when stored OAuth credentials existed and were cleared.
    pub cleared: bool,
}

/// One server definition parsed from a batch import file (`om mcp import <file>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpImportEntry {
    /// Validated non-secret server specification.
    pub spec: McpServerSpec,
    /// Optional secrets extracted when importing inline headers/env vars explicitly marked secret.
    pub secrets: McpSecretUpdate,
}

/// Validates a complete [`McpServerSpec`] before persisting or spawning.
pub fn validate_server_spec(spec: &McpServerSpec) -> Result<()> {
    if spec.name == KERNEL_GROUP_NAME || !is_valid_group_name(&spec.name) {
        return Err(McpError::InvalidArgument(format!(
            "invalid MCP server name '{}' (must be 1..={MAX_GROUP_NAME_LEN} ASCII [a-zA-Z0-9_-], without '__' or reserved '{KERNEL_GROUP_NAME}')",
            spec.name
        )));
    }
    if let Some(claim) = &spec.claim
        && claim.len() > MAX_CLAIM_BYTES
    {
        return Err(McpError::InvalidArgument(format!(
            "claim exceeds maximum length of {MAX_CLAIM_BYTES} bytes"
        )));
    }
    if let Some(instructions) = &spec.instructions
        && instructions.len() > MAX_INSTRUCTIONS_BYTES
    {
        return Err(McpError::InvalidArgument(format!(
            "instructions exceed maximum length of {MAX_INSTRUCTIONS_BYTES} bytes"
        )));
    }
    if let Some(secs) = spec.request_timeout_secs
        && (secs == 0 || secs > MAX_REQUEST_TIMEOUT_SECS)
    {
        return Err(McpError::InvalidArgument(format!(
            "request_timeout_secs must be within 1..={MAX_REQUEST_TIMEOUT_SECS}"
        )));
    }
    validate_tool_effects(&spec.tool_effects)?;

    match &spec.transport {
        McpTransportSpec::Stdio { command, env, .. } => {
            if command.trim().is_empty() {
                return Err(McpError::InvalidArgument(
                    "stdio transport requires a non-empty command".to_owned(),
                ));
            }
            validate_env_map(env)?;
        }
        McpTransportSpec::Http {
            url,
            headers,
            oauth,
            ..
        } => {
            validate_http_url(url, "MCP server url")?;
            validate_header_map(headers)?;
            if let Some(oauth) = oauth {
                validate_oauth_spec(oauth)?;
            }
        }
    }
    Ok(())
}

/// Validates a write-only [`McpSecretUpdate`] payload.
pub fn validate_secret_update(update: &McpSecretUpdate) -> Result<()> {
    if let Some(env) = &update.secret_env {
        validate_env_map(env)?;
    }
    for key in &update.unset_secret_env {
        validate_env_key(key)?;
    }
    if let Some(headers) = &update.secret_headers {
        validate_header_map(headers)?;
    }
    for name in &update.unset_secret_headers {
        validate_header_name(name)?;
    }
    if let Some(Some(secret)) = &update.oauth_client_secret
        && secret.trim().is_empty()
    {
        return Err(McpError::InvalidArgument(
            "oauth_client_secret cannot be empty".to_owned(),
        ));
    }
    Ok(())
}

/// Purely applies an [`McpServerPatchRequest`] onto `base`, validating the merged [`McpServerSpec`]
/// and any accompanying [`McpSecretUpdate`] without mutating external state.
pub fn apply_server_patch(
    base: &McpServerSpec,
    patch: &McpServerPatchRequest,
) -> Result<McpServerSpec> {
    if patch.name != base.name {
        return Err(McpError::InvalidArgument(format!(
            "patch target '{}' does not match existing server '{}'",
            patch.name, base.name
        )));
    }
    validate_secret_update(&patch.secrets)?;

    let mut next = base.clone();
    if let Some(enabled) = patch.enabled {
        next.enabled = enabled;
    }
    if let Some(exposure) = patch.exposure {
        next.exposure = exposure;
    }
    patch.claim.apply_to(&mut next.claim);
    patch.instructions.apply_to(&mut next.instructions);
    if let Some(allow_tools) = &patch.allow_tools {
        next.allow_tools.clone_from(allow_tools);
    }
    if let Some(deny_tools) = &patch.deny_tools {
        next.deny_tools.clone_from(deny_tools);
    }
    if let Some(mount_skills) = patch.mount_skills {
        next.mount_skills = mount_skills;
    }
    if let Some(allow_skills) = &patch.allow_skills {
        next.allow_skills.clone_from(allow_skills);
    }
    if let Some(deny_skills) = &patch.deny_skills {
        next.deny_skills.clone_from(deny_skills);
    }
    if let Some(pin_policy) = patch.pin_policy {
        next.pin_policy = pin_policy;
    }
    patch
        .request_timeout_secs
        .apply_to(&mut next.request_timeout_secs);
    if patch.clear_tool_effects {
        next.tool_effects.clear();
    }
    for tool_name in &patch.unset_tool_effects {
        let trimmed = tool_name.trim();
        if trimmed.is_empty() {
            return Err(McpError::InvalidArgument(
                "unset_tool_effects entries must not be empty".to_owned(),
            ));
        }
        next.tool_effects.remove(trimmed);
    }
    for (tool_name, effect) in &patch.tool_effects {
        next.tool_effects.insert(tool_name.clone(), effect.clone());
    }

    if let Some(tp) = &patch.transport {
        apply_transport_patch(&mut next.transport, tp)?;
    }

    validate_server_spec(&next)?;
    Ok(next)
}

fn validate_tool_effects(tool_effects: &BTreeMap<String, CapabilityEffect>) -> Result<()> {
    for (raw_name, effect) in tool_effects {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() || trimmed != raw_name || raw_name.len() > 128 {
            return Err(McpError::InvalidArgument(format!(
                "invalid tool_effects key '{raw_name}' (must be 1..=128 trimmed characters)"
            )));
        }
        if let Err((field, pattern)) = effect.validate_patterns() {
            return Err(McpError::InvalidArgument(format!(
                "tool_effects['{raw_name}'] has invalid effect.{field} resource pattern '{pattern}'"
            )));
        }
    }
    Ok(())
}

fn apply_transport_patch(target: &mut McpTransportSpec, patch: &McpTransportPatch) -> Result<()> {
    match (target, patch) {
        (
            McpTransportSpec::Stdio {
                command,
                args,
                cwd,
                env,
            },
            McpTransportPatch::Stdio {
                command: next_command,
                args: next_args,
                cwd: next_cwd,
                env: next_env,
                unset_env,
            },
        ) => {
            if let Some(c) = next_command {
                command.clone_from(c);
            }
            if let Some(a) = next_args {
                args.clone_from(a);
            }
            next_cwd.apply_to(cwd);
            for k in unset_env {
                validate_env_key(k)?;
                env.remove(k);
            }
            for (k, v) in next_env {
                env.insert(k.clone(), v.clone());
            }
            Ok(())
        }
        (
            McpTransportSpec::Http {
                url,
                headers,
                oauth,
                allow_private_oauth_addresses,
            },
            McpTransportPatch::Http {
                url: p_url,
                headers: p_hdrs,
                unset_headers,
                oauth: p_oauth,
                allow_private_oauth_addresses: p_priv,
            },
        ) => {
            if let Some(u) = p_url {
                url.clone_from(u);
            }
            for h in unset_headers {
                validate_header_name(h)?;
                headers.remove(h);
            }
            for (k, v) in p_hdrs {
                headers.insert(k.clone(), v.clone());
            }
            match p_oauth {
                PatchValue::Unchanged => {}
                PatchValue::Clear => *oauth = None,
                PatchValue::Set(op) => {
                    let slot = oauth.get_or_insert_with(McpOAuthSpec::default);
                    op.client_id.apply_to(&mut slot.client_id);
                    op.client_metadata_url
                        .apply_to(&mut slot.client_metadata_url);
                    if let Some(scopes) = &op.scopes {
                        slot.scopes.clone_from(scopes);
                    }
                    if let Some(allow_missing) = op.allow_missing_issuer {
                        slot.allow_missing_issuer = allow_missing;
                    }
                }
            }
            if let Some(allow_priv) = p_priv {
                *allow_private_oauth_addresses = *allow_priv;
            }
            Ok(())
        }
        _ => Err(McpError::InvalidArgument(
            "cannot change MCP transport kind via mcp.patch; use mcp.put to replace the server"
                .to_owned(),
        )),
    }
}

/// Redacted export descriptor pairing a non-secret [`McpServerSpec`] with vault secret key names
/// only (secret values are structurally excluded from this API).
#[derive(Debug, Clone, Copy)]
pub struct McpExportEntry<'a> {
    /// Non-secret server specification.
    pub spec: &'a McpServerSpec,
    /// Names of secret env vars stored in the host `0600` vault.
    pub secret_env_keys: &'a [String],
    /// Names of secret HTTP headers stored in the host `0600` vault.
    pub secret_header_keys: &'a [String],
}

/// Renders strictly redacted MCP server definitions into `format`.
///
/// Guarantees zero plaintext secret leakage: vault keys appear only as `${PLACEHOLDER}` references
/// or key-name annotations, and every output format remains round-trippable through
/// [`parse_import_manifest`].
pub fn render_export_manifest(
    entries: &[McpExportEntry<'_>],
    format: McpExportFormat,
) -> Result<String> {
    match format {
        McpExportFormat::McpServersJson => render_mcp_servers_json(entries),
        McpExportFormat::NativeJson => render_native_json(entries),
        McpExportFormat::Toml => render_native_toml(entries),
    }
}

fn render_mcp_servers_json(entries: &[McpExportEntry<'_>]) -> Result<String> {
    let mut servers = Map::with_capacity(entries.len());
    for entry in entries {
        let mut obj = Map::new();
        match &entry.spec.transport {
            McpTransportSpec::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                obj.insert("command".to_owned(), json!(command));
                if !args.is_empty() {
                    obj.insert("args".to_owned(), json!(args));
                }
                if let Some(dir) = cwd {
                    obj.insert("cwd".to_owned(), json!(dir));
                }
                let mut merged_env = env.clone();
                for key in entry.secret_env_keys {
                    merged_env
                        .entry(key.clone())
                        .or_insert_with(|| format!("${{{key}}}"));
                }
                if !merged_env.is_empty() {
                    obj.insert("env".to_owned(), json!(merged_env));
                }
            }
            McpTransportSpec::Http { url, headers, .. } => {
                obj.insert("url".to_owned(), json!(url));
                let mut merged_headers = headers.clone();
                for name in entry.secret_header_keys {
                    merged_headers
                        .entry(name.clone())
                        .or_insert_with(|| format!("${{{}}}", header_to_env_placeholder(name)));
                }
                if !merged_headers.is_empty() {
                    obj.insert("headers".to_owned(), json!(merged_headers));
                }
            }
        }
        if !entry.spec.enabled {
            obj.insert("disabled".to_owned(), json!(true));
        }
        servers.insert(entry.spec.name.clone(), Value::Object(obj));
    }
    serde_json::to_string_pretty(&json!({ "mcpServers": servers })).map_err(|err| {
        McpError::InvalidArgument(format!("serialize mcpServers export failed: {err}"))
    })
}

fn render_native_json(entries: &[McpExportEntry<'_>]) -> Result<String> {
    let specs: Vec<&McpServerSpec> = entries.iter().map(|e| e.spec).collect();
    let mut root = Map::new();
    root.insert("servers".to_owned(), json!(specs));

    let mut redacted = Map::new();
    for entry in entries {
        if entry.secret_env_keys.is_empty() && entry.secret_header_keys.is_empty() {
            continue;
        }
        let mut info = Map::new();
        if !entry.secret_env_keys.is_empty() {
            info.insert("secret_env".to_owned(), json!(entry.secret_env_keys));
        }
        if !entry.secret_header_keys.is_empty() {
            info.insert("secret_headers".to_owned(), json!(entry.secret_header_keys));
        }
        redacted.insert(entry.spec.name.clone(), Value::Object(info));
    }
    if !redacted.is_empty() {
        root.insert("redacted_secret_keys".to_owned(), Value::Object(redacted));
    }
    serde_json::to_string_pretty(&Value::Object(root)).map_err(|err| {
        McpError::InvalidArgument(format!("serialize native JSON export failed: {err}"))
    })
}

fn render_native_toml(entries: &[McpExportEntry<'_>]) -> Result<String> {
    #[derive(Serialize)]
    struct NativeTomlBundle<'a> {
        servers: Vec<&'a McpServerSpec>,
    }
    let bundle = NativeTomlBundle {
        servers: entries.iter().map(|e| e.spec).collect(),
    };
    let body = toml::to_string_pretty(&bundle)
        .map_err(|err| McpError::InvalidArgument(format!("serialize TOML export failed: {err}")))?;

    let mut header = String::new();
    for entry in entries {
        if !entry.secret_env_keys.is_empty() {
            let _ = writeln!(
                header,
                "# {}: redacted secret_env keys (stored in host 0600 vault): {}",
                entry.spec.name,
                entry.secret_env_keys.join(", ")
            );
        }
        if !entry.secret_header_keys.is_empty() {
            let _ = writeln!(
                header,
                "# {}: redacted secret_headers keys (stored in host 0600 vault): {}",
                entry.spec.name,
                entry.secret_header_keys.join(", ")
            );
        }
    }
    if header.is_empty() {
        Ok(body)
    } else {
        header.push('\n');
        header.push_str(&body);
        Ok(header)
    }
}

fn header_to_env_placeholder(header: &str) -> String {
    let mut out = String::with_capacity(header.len() + 7);
    out.push_str("SECRET_");
    for ch in header.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    out
}

/// Parses a batch MCP import manifest in either:
/// 1. Standard `{ "mcpServers": { "<name>": { "command" | "url", ... } } }` JSON format, or
/// 2. Native O-Machine `{ "servers": [ McpServerSpec, ... ] }` JSON or TOML format.
pub fn parse_import_manifest(raw: &str) -> Result<Vec<McpImportEntry>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(McpError::InvalidArgument(
            "import manifest is empty".to_owned(),
        ));
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|err| McpError::InvalidArgument(format!("invalid JSON manifest: {err}")))?;
        parse_import_json_value(&value)
    } else {
        #[derive(Deserialize)]
        struct NativeTomlBundle {
            servers: Vec<McpServerSpec>,
        }
        let bundle: NativeTomlBundle = toml::from_str(trimmed)
            .map_err(|err| McpError::InvalidArgument(format!("invalid TOML manifest: {err}")))?;
        let mut entries = Vec::with_capacity(bundle.servers.len());
        for spec in bundle.servers {
            validate_server_spec(&spec)?;
            entries.push(McpImportEntry {
                spec,
                secrets: McpSecretUpdate::default(),
            });
        }
        Ok(entries)
    }
}

fn parse_import_json_value(value: &Value) -> Result<Vec<McpImportEntry>> {
    if let Some(servers_val) = value.get("servers") {
        let specs: Vec<McpServerSpec> = serde_json::from_value(servers_val.clone())
            .map_err(|err| McpError::InvalidArgument(format!("invalid 'servers' array: {err}")))?;
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            validate_server_spec(&spec)?;
            out.push(McpImportEntry {
                spec,
                secrets: McpSecretUpdate::default(),
            });
        }
        return Ok(out);
    }

    if let Some(map) = value.get("mcpServers").and_then(Value::as_object) {
        let mut out = Vec::with_capacity(map.len());
        for (raw_name, item) in map {
            out.push(parse_standard_mcp_server_entry(raw_name, item)?);
        }
        return Ok(out);
    }

    if let Some(arr) = value.as_array() {
        let specs: Vec<McpServerSpec> = serde_json::from_value(Value::Array(arr.clone()))
            .map_err(|err| McpError::InvalidArgument(format!("invalid server list JSON: {err}")))?;
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            validate_server_spec(&spec)?;
            out.push(McpImportEntry {
                spec,
                secrets: McpSecretUpdate::default(),
            });
        }
        return Ok(out);
    }

    Err(McpError::InvalidArgument(
        "expected JSON object with 'mcpServers' or 'servers', or a TOML file with '[[servers]]'"
            .to_owned(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StandardMcpServerEntry {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default, alias = "serverUrl")]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    disabled: bool,
}

fn parse_standard_mcp_server_entry(raw_name: &str, item: &Value) -> Result<McpImportEntry> {
    let entry: StandardMcpServerEntry = serde_json::from_value(item.clone()).map_err(|err| {
        McpError::InvalidArgument(format!("invalid mcpServers['{raw_name}'] entry: {err}"))
    })?;
    let mut secrets = McpSecretUpdate::default();
    let transport = match (entry.command, entry.url) {
        (Some(command), None) => {
            let (plain_env, secret_env) = split_placeholder_vs_secret_map(entry.env);
            if !secret_env.is_empty() {
                secrets.secret_env = Some(secret_env);
            }
            McpTransportSpec::Stdio {
                command,
                args: entry.args,
                cwd: entry.cwd,
                env: plain_env,
            }
        }
        (None, Some(url)) => {
            let (plain_headers, secret_headers) = split_placeholder_vs_secret_map(entry.headers);
            if !secret_headers.is_empty() {
                secrets.secret_headers = Some(secret_headers);
            }
            McpTransportSpec::Http {
                url,
                headers: plain_headers,
                oauth: None,
                allow_private_oauth_addresses: false,
            }
        }
        (Some(_), Some(_)) => {
            return Err(McpError::InvalidArgument(format!(
                "mcpServers['{raw_name}'] cannot specify both 'command' and 'url'"
            )));
        }
        (None, None) => {
            return Err(McpError::InvalidArgument(format!(
                "mcpServers['{raw_name}'] must specify either 'command' (stdio) or 'url' (http)"
            )));
        }
    };

    let spec = McpServerSpec {
        name: raw_name.to_owned(),
        enabled: !entry.disabled,
        transport,
        exposure: AgentExposure::Bot,
        claim: None,
        instructions: None,
        allow_tools: Vec::new(),
        deny_tools: Vec::new(),
        mount_skills: true,
        allow_skills: Vec::new(),
        deny_skills: Vec::new(),
        pin_policy: McpPinPolicy::Warn,
        request_timeout_secs: None,
        tool_effects: BTreeMap::new(),
    };
    validate_server_spec(&spec)?;
    validate_secret_update(&secrets)?;
    Ok(McpImportEntry { spec, secrets })
}

/// Routes inline credentials (keys suggesting secrets with literal values) into the `0600` vault
/// during `om mcp import` so importing Claude Desktop / Cursor JSON never spills keys into SQLite.
fn split_placeholder_vs_secret_map(
    raw: BTreeMap<String, String>,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut plain = BTreeMap::new();
    let mut secret = BTreeMap::new();
    for (k, v) in raw {
        let uses_placeholder = v.contains("${") && v.contains('}');
        let looks_sensitive = {
            let lower = k.to_ascii_lowercase();
            lower.contains("token")
                || lower.contains("secret")
                || lower.contains("key")
                || lower.contains("password")
                || lower.contains("auth")
                || lower.contains("cookie")
        };
        if looks_sensitive && !uses_placeholder {
            secret.insert(k, v);
        } else {
            plain.insert(k, v);
        }
    }
    (plain, secret)
}

fn validate_oauth_spec(oauth: &McpOAuthSpec) -> Result<()> {
    if let Some(client_id) = &oauth.client_id
        && client_id.trim().is_empty()
    {
        return Err(McpError::InvalidArgument(
            "oauth.client_id cannot be empty".to_owned(),
        ));
    }
    if let Some(meta_url) = &oauth.client_metadata_url {
        let parsed = Url::parse(meta_url).map_err(|err| {
            McpError::InvalidArgument(format!("invalid oauth.client_metadata_url: {err}"))
        })?;
        if parsed.scheme() != "https" || parsed.path() == "/" || parsed.path().is_empty() {
            return Err(McpError::InvalidArgument(
                "oauth.client_metadata_url must be an HTTPS URL with a non-root path".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_http_url(raw: &str, label: &str) -> Result<()> {
    let parsed = Url::parse(raw)
        .map_err(|err| McpError::InvalidArgument(format!("invalid {label}: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(McpError::InvalidArgument(format!(
            "{label} must be an http:// or https:// URL with a host"
        )));
    }
    Ok(())
}

fn validate_env_key(key: &str) -> Result<()> {
    let mut bytes = key.bytes();
    let valid_key = bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_key {
        return Err(McpError::InvalidArgument(format!(
            "invalid environment variable name '{key}'"
        )));
    }
    Ok(())
}

fn validate_env_map(env: &BTreeMap<String, String>) -> Result<()> {
    for (key, val) in env {
        validate_env_key(key)?;
        if val.contains('\0') {
            return Err(McpError::InvalidArgument(format!(
                "environment variable '{key}' value cannot contain NUL bytes"
            )));
        }
    }
    Ok(())
}

fn validate_header_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(McpError::InvalidArgument(format!(
            "invalid HTTP header name '{name}'"
        )));
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection" | "mcp-session-id"
    ) {
        return Err(McpError::InvalidArgument(format!(
            "HTTP header '{name}' is reserved by the transport"
        )));
    }
    Ok(())
}

fn validate_header_map(headers: &BTreeMap<String, String>) -> Result<()> {
    for (name, val) in headers {
        validate_header_name(name)?;
        if val.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err(McpError::InvalidArgument(format!(
                "HTTP header '{name}' contains invalid control characters"
            )));
        }
    }
    Ok(())
}
