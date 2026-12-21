// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strict TOML configuration schema for `o-machine-server`.
//!
//! Every configuration structure enforces `#[serde(deny_unknown_fields)]` so typos or obsolete
//! keys fail fast instead of being silently ignored. Identity metadata (`display_name`, `handle`,
//! `endpoints`) is intentionally excluded from `config.toml` because `identity/identity_profile.json`
//! is its single cryptographic source of truth.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use oracle::{MediaPolicy, ModelOverride, RetryPolicy, WireProtocol};
use proto::runtime::{ExtensionInferenceGuardrails, ForegroundConcurrencyConfig};
use proto::{IrohRelayMode, ReasoningEffort};
use serde::{Deserialize, Serialize};

use crate::layout::WORKSPACE_DIR_NAME;

/// Supported `config.toml` schema version.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;
/// Canonical default TCP bind address (`[server].bind`).
pub const DEFAULT_BIND: &str = "127.0.0.1:8080";
/// Canonical default primary model route/ID (`[kernel].default_model`).
pub const DEFAULT_MODEL: &str = "default";
/// Canonical default diagnostic log filter (`[logging].level`).
pub const DEFAULT_LOG_LEVEL: &str = "info";
/// Canonical default rolling log filename prefix (`[logging.file].file_prefix`).
pub const DEFAULT_LOG_FILE_PREFIX: &str = "o-machine-server";

/// Top-level `o-machine-server` configuration resolved from `Default < config.toml < OMACHINE_* env < CLI flags`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonConfig {
    /// Configuration schema version (must equal [`CONFIG_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Network listener, advertised endpoints, transport limits, and shutdown timeout.
    #[serde(default)]
    pub server: ServerSection,
    /// Persistence backend selection (`[storage]`).
    #[serde(default)]
    pub storage: StorageSection,
    /// Cloud agent sandbox workspace location (`[workspace]`).
    #[serde(default)]
    pub workspace: WorkspaceSection,
    /// Unified diagnostic logging & rolling file rotation (`[logging]`).
    #[serde(default)]
    pub logging: LoggingSection,
    /// Microkernel model routing defaults and execution guardrails (`[kernel]`).
    #[serde(default)]
    pub kernel: KernelSection,
    /// Multi-vendor LLM provider and route defaults (`[oracle]`).
    #[serde(default)]
    pub oracle: OracleSection,
    /// Remote extension download policies and external sidecar configuration (`[extensions]`).
    #[serde(default, skip_serializing_if = "is_default_extensions")]
    pub extensions: ExtensionsSection,
    /// Host-managed self-administration extension supervision (`[self_ops]`).
    #[serde(default, skip_serializing_if = "is_default_self_ops")]
    pub self_ops: SelfOpsSection,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            server: ServerSection::default(),
            storage: StorageSection::default(),
            workspace: WorkspaceSection::default(),
            logging: LoggingSection::default(),
            kernel: KernelSection::default(),
            oracle: OracleSection::default(),
            extensions: ExtensionsSection::default(),
            self_ops: SelfOpsSection::default(),
        }
    }
}

/// `[server.rate_limit]` sub-section controlling public-endpoint and auth-failure rate limiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitSection {
    /// Master switch (`true` by default; `false` disables all gateway rate limits).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Per-IP requests per minute for `GET /v1/identity` (`30` default; `0` disables bucket).
    #[serde(default = "default_identity_per_min")]
    pub identity_per_min: u32,
    /// Per-IP requests per minute for `POST /v1/pair/redeem` (`10` default; `0` disables bucket).
    #[serde(default = "default_pair_redeem_per_min")]
    pub pair_redeem_per_min: u32,
    /// Per-IP `401 Unauthorized` failures per minute before early `429` shedding (`20` default; `0` disables).
    #[serde(default = "default_auth_failures_per_min")]
    pub auth_failures_per_min: u32,
    /// Global aggregate bucket multiplier for unauthenticated public endpoints (`10` default; `0` disables global caps).
    #[serde(default = "default_global_multiplier")]
    pub global_multiplier: u32,
}

impl Default for RateLimitSection {
    fn default() -> Self {
        Self {
            enabled: true,
            identity_per_min: default_identity_per_min(),
            pair_redeem_per_min: default_pair_redeem_per_min(),
            auth_failures_per_min: default_auth_failures_per_min(),
            global_multiplier: default_global_multiplier(),
        }
    }
}

fn is_default_rate_limit(r: &RateLimitSection) -> bool {
    r == &RateLimitSection::default()
}

/// `[server.iroh]` sub-section configuring optional QUIC NAT-traversal transport (`iroh://`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrohSection {
    /// Enable the secondary Iroh QUIC transport listener (`false` by default — strictly opt-in).
    #[serde(default)]
    pub enabled: bool,
    /// Relay server strategy (`"default"` | `"custom"` | `"disabled"`).
    #[serde(default)]
    pub relay_mode: IrohRelayMode,
    /// Explicit relay server URLs (required when `relay_mode = "custom"`, max 4, `https://` or loopback `http://`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_urls: Vec<String>,
    /// Publish this server's `EndpointId` to n0 public Pkarr/DNS discovery (`false` by default for
    /// privacy; pairing tickets embed explicit relay hints so clients connect without global DNS).
    #[serde(default)]
    pub publish_discovery: bool,
}

fn is_default_iroh(iroh: &IrohSection) -> bool {
    iroh == &IrohSection::default()
}

/// `[server]` section in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    /// TCP socket address to bind (`"127.0.0.1:8080"` default).
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Public/LAN HTTP(S) endpoints advertised in pairing QR codes and initial identity setup.
    #[serde(default)]
    pub advertised_endpoints: Vec<String>,
    /// Optional explicit CORS allowed origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors_allowed_origins: Option<Vec<String>>,
    /// Trusted reverse-proxy IPs or CIDRs (`"127.0.0.1/32"`, `"10.0.0.0/8"`, `"::1/128"`) allowed to
    /// supply `X-Forwarded-For` client IPs (empty by default so spoofing is impossible).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<String>,
    /// Public-endpoint and auth-failure token-bucket rate limiting thresholds.
    #[serde(default, skip_serializing_if = "is_default_rate_limit")]
    pub rate_limit: RateLimitSection,
    /// Optional Iroh QUIC NAT-traversal listener configuration (`[server.iroh]`).
    #[serde(default, skip_serializing_if = "is_default_iroh")]
    pub iroh: IrohSection,
    /// WebSocket Ping heartbeat interval in seconds (`20` default).
    #[serde(default = "default_ping_secs")]
    pub ping_interval_secs: u64,
    /// WebSocket Pong timeout ceiling in seconds (`45` default; must exceed `ping_interval_secs`).
    #[serde(default = "default_pong_secs")]
    pub pong_timeout_secs: u64,
    /// Maximum raw binary blob upload size in MiB (`50` default).
    #[serde(default = "default_max_blob_mb")]
    pub max_blob_upload_mb: usize,
    /// Maximum concurrent WebSocket connections across all planes (`512` default; `0` disables).
    #[serde(default = "default_max_ws_connections")]
    pub max_ws_connections: usize,
    /// Maximum graceful shutdown drain timeout in seconds (`5` default).
    #[serde(default = "default_shutdown_timeout_secs")]
    pub shutdown_timeout_secs: u64,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            advertised_endpoints: Vec::new(),
            cors_allowed_origins: None,
            trusted_proxies: Vec::new(),
            rate_limit: RateLimitSection::default(),
            iroh: IrohSection::default(),
            ping_interval_secs: default_ping_secs(),
            pong_timeout_secs: default_pong_secs(),
            max_blob_upload_mb: default_max_blob_mb(),
            max_ws_connections: default_max_ws_connections(),
            shutdown_timeout_secs: default_shutdown_timeout_secs(),
        }
    }
}

/// SQLite WAL durability mode (`[storage].sync` for `backend = "sqlite_fs"`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqliteSyncMode {
    /// `PRAGMA synchronous = NORMAL` — crash-safe in WAL mode with high write throughput (default).
    #[default]
    Normal,
    /// `PRAGMA synchronous = FULL` — fsyncs every WAL commit for maximum power-loss durability.
    Full,
}

impl SqliteSyncMode {
    /// Converts into [`storage::SqliteSyncMode`].
    #[inline]
    #[must_use]
    pub const fn to_storage_sync_mode(self) -> storage::SqliteSyncMode {
        match self {
            Self::Normal => storage::SqliteSyncMode::Normal,
            Self::Full => storage::SqliteSyncMode::Full,
        }
    }
}

/// `[storage]` section selecting the concrete persistence backend assembled by `assembly.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageSection {
    /// Durable local SQLite (WAL) + sharded content-addressed filesystem blob storage under
    /// `<data-dir>/data/` (`o-machine.db` and `blobs/`).
    SqliteFs {
        /// SQLite WAL durability level (`"normal"` default or `"full"`).
        #[serde(default)]
        sync: SqliteSyncMode,
        /// Maximum concurrent WAL read connections (`4` default; must be `1..=64`).
        #[serde(default = "default_sqlite_read_pool_size")]
        read_pool_size: usize,
    },
    /// Volatile in-memory backend: events, bots, tokens, pairings, and blobs live in RAM and reset
    /// on restart while `identity/` and `config.toml` remain persisted on disk.
    InMemory {},
}

impl Default for StorageSection {
    fn default() -> Self {
        Self::SqliteFs {
            sync: SqliteSyncMode::default(),
            read_pool_size: default_sqlite_read_pool_size(),
        }
    }
}

impl StorageSection {
    /// Canonical `snake_case` backend identifier matching TOML and CLI arguments.
    #[inline]
    #[must_use]
    pub const fn backend_name(&self) -> &'static str {
        match self {
            Self::SqliteFs { .. } => "sqlite_fs",
            Self::InMemory {} => "in_memory",
        }
    }

    /// Returns `true` when this backend drops runtime state across server restarts.
    #[inline]
    #[must_use]
    pub const fn is_volatile(&self) -> bool {
        match self {
            Self::SqliteFs { .. } => false,
            Self::InMemory {} => true,
        }
    }

    /// Parses a canonical backend identifier string (used by CLI flags and `OMACHINE_STORAGE_BACKEND`).
    pub fn from_backend_name(raw: &str) -> std::result::Result<Self, String> {
        match raw.trim() {
            "sqlite_fs" => Ok(Self::default()),
            "in_memory" => Ok(Self::InMemory {}),
            other => Err(format!(
                "unsupported storage backend '{other}' (available: sqlite_fs, in_memory)"
            )),
        }
    }
}

/// `[workspace]` section configuring the sandboxed cloud agent working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSection {
    /// Relative (under `<data-dir>`) or absolute workspace directory path (`"workspace"` default).
    #[serde(default = "default_workspace_dir")]
    pub dir: PathBuf,
}

impl Default for WorkspaceSection {
    fn default() -> Self {
        Self {
            dir: default_workspace_dir(),
        }
    }
}

/// Diagnostic log rendering style for `stderr` and optional rolling files.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    /// Human-readable formatted logs (default; auto-colorized on interactive TTYs).
    #[default]
    Pretty,
    /// Concise single-line key-value logs.
    Compact,
    /// Structured NDJSON logs ideal for Docker, Loki, Datadog, or ELK pipelines.
    Json,
}

impl LogFormat {
    /// Canonical `snake_case` format name.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pretty => "pretty",
            Self::Compact => "compact",
            Self::Json => "json",
        }
    }

    /// Parses a canonical format string (`pretty`, `compact`, or `json`).
    pub fn parse(raw: &str) -> std::result::Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pretty" => Ok(Self::Pretty),
            "compact" => Ok(Self::Compact),
            "json" => Ok(Self::Json),
            other => Err(format!(
                "invalid log format '{other}' (expected pretty, compact, or json)"
            )),
        }
    }
}

/// Time-based rotation cadence for optional rolling file logs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogRotation {
    /// Rotate once per UTC calendar day (`o-machine-server.YYYY-MM-DD.log`).
    #[default]
    Daily,
    /// Rotate once per UTC hour (`o-machine-server.YYYY-MM-DD-HH.log`).
    Hourly,
    /// Single file without time-based rotation (use external `logrotate`).
    Never,
}

/// `[logging.file]` sub-section configuring optional non-blocking rolling file output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileLoggingSection {
    /// Enable non-blocking rolling log files under `<data-dir>/logs` (`false` default for 12-factor containers).
    #[serde(default)]
    pub enabled: bool,
    /// Optional custom directory override (defaults to `<data-dir>/logs` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    /// Filename prefix before date/extension (`"o-machine-server"` default).
    #[serde(default = "default_log_file_prefix")]
    pub file_prefix: String,
    /// Rotation interval (`"daily"` default).
    #[serde(default)]
    pub rotation: LogRotation,
    /// Maximum number of rotated log files retained on disk (`14` default; older files auto-pruned).
    #[serde(default = "default_log_max_files")]
    pub max_files: usize,
}

impl Default for FileLoggingSection {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: None,
            file_prefix: default_log_file_prefix(),
            rotation: LogRotation::Daily,
            max_files: default_log_max_files(),
        }
    }
}

/// `[logging]` section controlling the unified daemon `tracing` subscriber in `logging.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingSection {
    /// `EnvFilter` directive (e.g. `"info"`, `"debug"`, `"o_machine_server=debug,gateway=info"`).
    #[serde(default = "default_log_level")]
    pub level: String,
    /// Output format (`"pretty"`, `"compact"`, or `"json"`).
    #[serde(default)]
    pub format: LogFormat,
    /// Optional non-blocking rolling file output configuration.
    #[serde(default)]
    pub file: FileLoggingSection,
}

impl Default for LoggingSection {
    fn default() -> Self {
        Self {
            level: default_log_level(),
            format: LogFormat::Pretty,
            file: FileLoggingSection::default(),
        }
    }
}

/// `[kernel]` section in `config.toml` providing startup defaults for `KernelConfig`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelSection {
    /// Primary model route/ID for Foreground inference and Foreground compaction.
    #[serde(default = "default_model_name")]
    pub default_model: String,
    /// Optional dedicated model route/ID for specialist Bots (`None` falls back to `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_model: Option<String>,
    /// Optional lightweight utility model route/ID (`None` falls back to `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utility_model: Option<String>,
    /// Optional dedicated lightweight model route/ID for Tier-2 semantic commutativity arbitration
    /// (`None` falls back to `utility_model`, then `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbiter_model: Option<String>,
    /// Optional default reasoning effort for Foreground turns (`None` uses provider default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<ReasoningEffort>,
    /// Optional default reasoning effort for specialist Bot turns (`None` uses provider default;
    /// never inherits `default_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_reasoning_effort: Option<ReasoningEffort>,
    /// Optional independent reasoning effort for `ModelSlot::Utility` (`None` uses provider default;
    /// never inherits `default_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utility_reasoning_effort: Option<ReasoningEffort>,
    /// Optional independent reasoning effort for `ModelSlot::Arbiter` (`None` uses provider default;
    /// never inherits `utility_reasoning_effort` or `default_reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arbiter_reasoning_effort: Option<ReasoningEffort>,
    /// Sliding capability liveness timeout in seconds (`180` default; `0` disables).
    #[serde(default = "default_cap_idle_secs")]
    pub capability_idle_timeout_secs: u64,
    /// Prompt-cache TTL horizon in seconds before cold-cache historical media pruning activates (`300` default; `0` disables).
    #[serde(
        default = "default_media_cache_ttl_secs",
        skip_serializing_if = "is_default_media_cache_ttl_secs"
    )]
    pub media_cache_ttl_secs: u64,
    /// Number of recent completed turns whose media stay inline during cold-cache pruning (`2` default).
    #[serde(
        default = "default_media_keep_recent_turns",
        skip_serializing_if = "is_default_media_keep_recent_turns"
    )]
    pub media_keep_recent_turns: usize,
    /// Retention horizon in days for persisted telemetry (`metrics`, `usage`, `traces`);
    /// defaults to `90` days (`0` disables automatic pruning).
    #[serde(default = "default_telemetry_retention_days")]
    pub telemetry_retention_days: u32,
    /// Maximum cross-extension Control Plane RPC relay hops (`8` default; `1..=32`).
    #[serde(
        default = "default_control_max_hops",
        skip_serializing_if = "is_default_control_max_hops"
    )]
    pub control_max_hops: u8,
    /// Maximum causal relay hops for asynchronous custom signals (`8` default; `1..=32`).
    #[serde(
        default = "default_signal_max_hops",
        skip_serializing_if = "is_default_signal_max_hops"
    )]
    pub signal_max_hops: u8,
    /// Sliding 60-second custom `signal.emit` rate limit per extension (`120` default; `0` disables).
    #[serde(
        default = "default_signal_max_emits_per_minute",
        skip_serializing_if = "is_default_signal_max_emits_per_minute"
    )]
    pub signal_max_emits_per_minute: u32,
    /// Host-enforced guardrails for extension `inference.generate` Syscalls.
    #[serde(default, skip_serializing_if = "is_default_ext_inference")]
    pub extension_inference: ExtensionInferenceGuardrails,
    /// Concurrent speculative Foreground trajectory limits and asymmetric Tier-2 conflict thresholds.
    #[serde(default, skip_serializing_if = "is_default_foreground_concurrency")]
    pub foreground_concurrency: ForegroundConcurrencyConfig,
}

impl Default for KernelSection {
    fn default() -> Self {
        Self {
            default_model: default_model_name(),
            bot_model: None,
            utility_model: None,
            arbiter_model: None,
            default_reasoning_effort: None,
            bot_reasoning_effort: None,
            utility_reasoning_effort: None,
            arbiter_reasoning_effort: None,
            capability_idle_timeout_secs: default_cap_idle_secs(),
            media_cache_ttl_secs: default_media_cache_ttl_secs(),
            media_keep_recent_turns: default_media_keep_recent_turns(),
            telemetry_retention_days: default_telemetry_retention_days(),
            control_max_hops: default_control_max_hops(),
            signal_max_hops: default_signal_max_hops(),
            signal_max_emits_per_minute: default_signal_max_emits_per_minute(),
            extension_inference: ExtensionInferenceGuardrails::default(),
            foreground_concurrency: ForegroundConcurrencyConfig::default(),
        }
    }
}

fn is_default_ext_inference(g: &ExtensionInferenceGuardrails) -> bool {
    g == &ExtensionInferenceGuardrails::default()
}

fn is_default_foreground_concurrency(c: &ForegroundConcurrencyConfig) -> bool {
    c == &ForegroundConcurrencyConfig::default()
}

const fn default_control_max_hops() -> u8 {
    proto::runtime::DEFAULT_CONTROL_MAX_HOPS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_control_max_hops(v: &u8) -> bool {
    *v == proto::runtime::DEFAULT_CONTROL_MAX_HOPS
}

const fn default_signal_max_hops() -> u8 {
    proto::runtime::DEFAULT_SIGNAL_MAX_HOPS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_signal_max_hops(v: &u8) -> bool {
    *v == proto::runtime::DEFAULT_SIGNAL_MAX_HOPS
}

const fn default_signal_max_emits_per_minute() -> u32 {
    proto::runtime::DEFAULT_SIGNAL_MAX_EMITS_PER_MINUTE
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_signal_max_emits_per_minute(v: &u32) -> bool {
    *v == proto::runtime::DEFAULT_SIGNAL_MAX_EMITS_PER_MINUTE
}

const fn default_media_cache_ttl_secs() -> u64 {
    proto::runtime::DEFAULT_MEDIA_CACHE_TTL_MS / 1_000
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_media_cache_ttl_secs(v: &u64) -> bool {
    *v == default_media_cache_ttl_secs()
}

const fn default_media_keep_recent_turns() -> usize {
    proto::runtime::DEFAULT_MEDIA_KEEP_RECENT_TURNS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_media_keep_recent_turns(v: &usize) -> bool {
    *v == proto::runtime::DEFAULT_MEDIA_KEEP_RECENT_TURNS
}

/// External sidecar extension registration loaded from a non-world-readable secret file
/// (`[[extensions.external]]` or `--external-extension <manifest_path>=<token_path>`).
///
/// Every external sidecar binds an explicit least-privilege [`proto::ExtensionPermissions`] policy
/// identical to host-supervised extensions — either by referencing a canonical `extension.toml`
/// (`manifest_file`, optionally paired with `extension_id` to mount multiple instances of the same
/// package) or by declaring inline `extension_id` + `[permissions]` (mutually exclusive with
/// `manifest_file`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalExtensionEntry {
    /// Path to a canonical `extension.toml` manifest (mutually exclusive with inline `permissions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_file: Option<PathBuf>,
    /// Local mount `ExtensionId` (required when `manifest_file` is omitted; optional mount override
    /// when `manifest_file` is set, mirroring `--as <id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_id: Option<String>,
    /// Inline declarative `[permissions]` matching `extension.toml` (mutually exclusive with `manifest_file`;
    /// defaults to deny-all minimal permissions when omitted alongside `extension_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<proto::ExtensionPermissionsSection>,
    /// Path to a non-world-readable secret file (`0400`/`0600` or container `0440`/`0640` mount).
    pub token_file: PathBuf,
    /// Optional human-readable audit label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `[extensions]` section controlling server-side remote bundle installs, trust policy, snapshots,
/// and external sidecars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionsSection {
    /// Optional strict host allowlist for remote `ext.install(Url)` downloads
    /// (empty = allow any public HTTPS host).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_install_hosts: Vec<String>,
    /// Explicit hostnames permitted to resolve to private/loopback IPs or use plaintext `http://`
    /// (intended exclusively for private enterprise mirrors and local integration tests).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_private_registry_hosts: Vec<String>,
    /// Maximum remote `.tar.gz` bundle download size in MiB (`128` default; must be `>= 1`).
    #[serde(default = "default_max_remote_bundle_mb")]
    pub max_remote_bundle_mb: usize,
    /// Supply-chain signature enforcement policy (`strict` default | `enforced`).
    #[serde(default)]
    pub trust_policy: proto::ExtensionTrustPolicy,
    /// Maximum non-CoW `data/` snapshot size in MiB during pre-upgrade 4-in-1 backup (`1024` default; `>= 1`).
    #[serde(default = "default_max_snapshot_mb")]
    pub max_snapshot_mb: usize,
    /// Pre-shared least-privilege external sidecar extensions loaded from Docker/Kubernetes/systemd
    /// secret files and bound to canonical `TokenPolicy::extension(ExtensionPermissions)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<ExternalExtensionEntry>,
}

impl Default for ExtensionsSection {
    fn default() -> Self {
        Self {
            allowed_install_hosts: Vec::new(),
            allow_private_registry_hosts: Vec::new(),
            max_remote_bundle_mb: default_max_remote_bundle_mb(),
            trust_policy: proto::ExtensionTrustPolicy::Strict,
            max_snapshot_mb: default_max_snapshot_mb(),
            external: Vec::new(),
        }
    }
}

fn is_default_extensions(ext: &ExtensionsSection) -> bool {
    ext == &ExtensionsSection::default()
}

const fn default_max_remote_bundle_mb() -> usize {
    128
}

const fn default_max_snapshot_mb() -> usize {
    1024
}

/// `[self_ops]` section controlling host-supervised `oms-ext-ops` self-administration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelfOpsSection {
    /// Host-supervise sibling `oms-ext-ops` with ephemeral in-memory tokens (`true` default).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional explicit path to `oms-ext-ops` (defaults to sibling of `oms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops_bin: Option<PathBuf>,
    /// Optional explicit path to `om` CLI (defaults to sibling of `oms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub om_bin: Option<PathBuf>,
}

impl Default for SelfOpsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            ops_bin: None,
            om_bin: None,
        }
    }
}

fn is_default_self_ops(self_ops: &SelfOpsSection) -> bool {
    self_ops == &SelfOpsSection::default()
}

/// `[oracle]` section in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OracleSection {
    /// Auto-discover configured LLM providers from standard environment variables (`true` default).
    #[serde(default = "default_true")]
    pub discover_from_env: bool,
    /// Pre-first-delta transient retry and backoff policy (`[oracle.retry]`).
    #[serde(default, skip_serializing_if = "is_default_retry_policy")]
    pub retry: RetryPolicy,
    /// Cross-provider multimodal compression, pre-flight validation, and request-budget policy (`[oracle.media]`).
    #[serde(default, skip_serializing_if = "is_default_media_policy")]
    pub media: MediaPolicy,
    /// Explicit provider entries (`api_key` and `headers` support `"${ENV_VAR}"` expansion).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderEntry>,
    /// Named model route aliases mapping to ordered failover targets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Vec<RouteEntry>>,
}

impl Default for OracleSection {
    fn default() -> Self {
        Self {
            discover_from_env: true,
            retry: RetryPolicy::default(),
            media: MediaPolicy::default(),
            providers: BTreeMap::new(),
            routes: BTreeMap::new(),
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_retry_policy(policy: &RetryPolicy) -> bool {
    *policy == RetryPolicy::default()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_media_policy(policy: &MediaPolicy) -> bool {
    *policy == MediaPolicy::default()
}

/// Explicit LLM provider declaration inside `[oracle.providers.<id>]`.
///
/// Implements custom [`fmt::Debug`] so `api_key` is never leaked in logs or panic messages.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntry {
    /// Upstream wire protocol (`"open_ai_chat"`, `"open_ai_responses"`, `"anthropic"`, `"gemini"`).
    pub protocol: WireProtocol,
    /// Provider base URL.
    pub base_url: String,
    /// Optional API key (prefer `"${ENV_VAR}"` placeholder to keep secrets out of TOML files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Optional static HTTP headers (values also support `"${ENV_VAR}"` expansion).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional per-model capability, context, and pricing overrides taking precedence over `models.dev`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelOverride>,
}

impl fmt::Debug for ProviderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEntry")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field(
                "api_key",
                &self.api_key.as_deref().map(redacted_secret_label),
            )
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("models_count", &self.models.len())
            .finish()
    }
}

/// Single ordered target inside an `[[oracle.routes.<alias>]]` failover chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteEntry {
    /// Provider identifier.
    pub provider: String,
    /// Concrete model ID.
    pub model: String,
}

/// Returns `"[REDACTED]"` for literal secrets while keeping `"${ENV_VAR}"` references readable.
pub(crate) fn redacted_secret_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.starts_with("${") && trimmed.ends_with('}') && trimmed.len() > 3 {
        trimmed
    } else {
        "[REDACTED]"
    }
}

const fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

fn default_bind() -> String {
    DEFAULT_BIND.to_owned()
}

fn default_workspace_dir() -> PathBuf {
    PathBuf::from(WORKSPACE_DIR_NAME)
}

fn default_log_level() -> String {
    DEFAULT_LOG_LEVEL.to_owned()
}

fn default_log_file_prefix() -> String {
    DEFAULT_LOG_FILE_PREFIX.to_owned()
}

const fn default_log_max_files() -> usize {
    14
}

fn default_model_name() -> String {
    DEFAULT_MODEL.to_owned()
}

const fn default_ping_secs() -> u64 {
    20
}

const fn default_pong_secs() -> u64 {
    45
}

const fn default_max_blob_mb() -> usize {
    50
}

const fn default_shutdown_timeout_secs() -> u64 {
    5
}

const fn default_cap_idle_secs() -> u64 {
    180
}

const fn default_telemetry_retention_days() -> u32 {
    90
}

const fn default_true() -> bool {
    true
}

const fn default_sqlite_read_pool_size() -> usize {
    storage::DEFAULT_READ_POOL_SIZE
}

const fn default_identity_per_min() -> u32 {
    gateway::DEFAULT_IDENTITY_PER_MIN
}

const fn default_pair_redeem_per_min() -> u32 {
    gateway::DEFAULT_PAIR_REDEEM_PER_MIN
}

const fn default_auth_failures_per_min() -> u32 {
    gateway::DEFAULT_AUTH_FAILURES_PER_MIN
}

const fn default_global_multiplier() -> u32 {
    gateway::DEFAULT_GLOBAL_MULTIPLIER
}

const fn default_max_ws_connections() -> usize {
    gateway::DEFAULT_MAX_WS_CONNECTIONS
}
