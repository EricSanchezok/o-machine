// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable contracts, constants, configuration, and errors shared across
//! `oms-ext-browser` (`host` feature) and `om-browser` (`client` feature).

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use proto::Value;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default capability group name registered by `oms-ext-browser`.
pub const DEFAULT_BROWSER_GROUP: &str = "browser";

/// Default Control Plane namespace exposed by a primary `oms-ext-browser` instance (`browser.*`).
pub const DEFAULT_BROWSER_CONTROL_NAMESPACE: &str = "browser";

/// Canonical `BeforeInfer` hook identifier injecting live owned-tab state into `Zone 3A`.
pub const HOOK_BEFORE_INFER_TABS: &str = "browser_tabs";

/// Tool name: tab, profile, and URL navigation lifecycle.
pub const TOOL_OPEN: &str = "open";
/// Tool name: ARIA snapshot, diff, text, screenshot, capture, and PDF export.
pub const TOOL_SNAPSHOT: &str = "snapshot";
/// Tool name: single-step or batched page interaction, upload, and zero-plaintext `fill_secret`.
pub const TOOL_ACT: &str = "act";
/// Tool name: authenticated URL download streamed directly into `BlobStore`.
pub const TOOL_DOWNLOAD: &str = "download";
/// Tool name: runtime diagnostics (`console`, `errors`, `network`, gated `eval`).
pub const TOOL_INSPECT: &str = "inspect";
/// Tool name: human-in-the-loop pause/status/resume tab handoff.
pub const TOOL_HANDOFF: &str = "handoff";

/// Control Plane action: runtime status, backend health, profiles, instances, and active tabs.
pub const CONTROL_STATUS: &str = "status";
/// Control Plane action: list named persistent profiles.
pub const CONTROL_PROFILE_LIST: &str = "profile.list";
/// Control Plane action: create a named persistent profile.
pub const CONTROL_PROFILE_CREATE: &str = "profile.create";
/// Control Plane action: delete a named persistent profile.
pub const CONTROL_PROFILE_DELETE: &str = "profile.delete";
/// Control Plane action: list active tabs and owners.
pub const CONTROL_TAB_LIST: &str = "tab.list";
/// Control Plane action: close a tab by ID (or all tabs for a bot).
pub const CONTROL_TAB_CLOSE: &str = "tab.close";
/// Control Plane action: direct human coordinate mouse/wheel/keyboard/`insert_text` input.
pub const CONTROL_TAB_INPUT: &str = "tab.input";
/// Control Plane action: pause a tab for human takeover.
pub const CONTROL_HANDOFF_PAUSE: &str = "handoff.pause";
/// Control Plane action: resume a paused handoff tab.
pub const CONTROL_HANDOFF_RESUME: &str = "handoff.resume";
/// Control Plane action: list encrypted saved browser states.
pub const CONTROL_STATE_LIST: &str = "state.list";
/// Control Plane action: save encrypted browser state from a tab.
pub const CONTROL_STATE_SAVE: &str = "state.save";
/// Control Plane action: restore encrypted browser state into a tab.
pub const CONTROL_STATE_LOAD: &str = "state.load";
/// Control Plane action: delete an encrypted saved state file.
pub const CONTROL_STATE_DELETE: &str = "state.delete";
/// Control Plane action: list redacted credential vault metadata (`id`, `domains`, `has_totp`).
pub const CONTROL_CREDENTIAL_LIST: &str = "credential.list";
/// Control Plane action: upsert a domain-bound web credential into the encrypted vault.
pub const CONTROL_CREDENTIAL_SET: &str = "credential.set";
/// Control Plane action: remove a credential entry from the encrypted vault.
pub const CONTROL_CREDENTIAL_DELETE: &str = "credential.delete";

/// Default maximum tabs in the shared ephemeral pool.
pub const DEFAULT_MAX_POOL_TABS: usize = 20;
/// Default maximum concurrent isolated ephemeral Chrome instances (`isolated: true`).
pub const DEFAULT_MAX_EPHEMERAL_INSTANCES: usize = 2;
/// Default idle timeout before stopping an empty shared ephemeral pool instance (seconds).
pub const DEFAULT_POOL_IDLE_SECS: u64 = 300;
/// Default idle timeout before hibernating an idle persistent profile instance (seconds).
pub const DEFAULT_PROFILE_IDLE_SECS: u64 = 600;
/// Default maximum inline UTF-8 byte budget for text/ARIA snapshot results (`64 KiB`).
pub const DEFAULT_MAX_INLINE_SNAPSHOT_BYTES: usize = 64 * 1024;
/// Default maximum byte budget injected into `Zone 3A` by `BeforeInfer` (`2 KiB`).
pub const DEFAULT_MAX_BEFORE_INFER_BYTES: usize = 2_048;
/// Default maximum upload payload size (`10 MiB`, matching `PinchTab`'s default cap).
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 10 * 1024 * 1024;
/// Default maximum download payload size (`20 MiB`, matching `PinchTab`'s default cap).
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 20 * 1024 * 1024;
/// Default `BeforeInfer` hook timeout in milliseconds.
pub const DEFAULT_BEFORE_INFER_TIMEOUT_MS: u64 = 100;

/// Result alias for `om-ext-browser`.
pub type Result<T> = std::result::Result<T, BrowserError>;

/// Domain error surfaced across `om-ext-browser`.
#[derive(Debug, Error)]
pub enum BrowserError {
    /// Caller supplied malformed or disallowed arguments.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Requested tab, profile, state, or credential does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Caller does not own the requested tab or lacks authorization.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Security guard blocked an unsafe URL, SSRF target, phishing origin, or disabled feature.
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// State conflict such as `tab_paused_handoff` (`409`).
    #[error("conflict ({code}): {message}")]
    Conflict {
        /// Machine-readable conflict code (e.g. `"tab_paused_handoff"`).
        code: String,
        /// Human-readable explanation.
        message: String,
    },
    /// An ordered sequence stopped. Carry the original error code and completed prefix.
    #[error(
        "Stopped at steps[{index}] ({op}). {message} Later steps did not run. Do not replay earlier steps."
    )]
    ActionStopped {
        /// Number of completed steps and zero-based index of the first incomplete step.
        index: usize,
        /// Operation name only. Arguments may contain sensitive input.
        op: &'static str,
        /// Stable failure code.
        code: String,
        /// Recovery guidance safe to show to the caller.
        message: String,
    },
    /// Operational ceiling reached (tabs, isolated instances, or byte budgets).
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// Invocation was cooperatively cancelled via `CancelToken`.
    #[error("cancelled")]
    Cancelled,
    /// Underlying browser backend process or HTTP error.
    #[error("browser backend error: {0}")]
    Backend(String),
    /// Transport failure talking to `oms` `/v1/blobs` or Control Plane.
    #[error("transport error: {0}")]
    Transport(String),
    /// Encrypted credential vault read/write/decryption error.
    #[error("vault error: {0}")]
    Vault(String),
    /// Local filesystem or process I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl BrowserError {
    /// Stable `snake_case` machine error code mapped to `ExtensionHandlerError`.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidArgument(_) => "invalid_argument",
            Self::NotFound(_) => "not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::Conflict { code, .. } | Self::ActionStopped { code, .. } => code.as_str(),
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::Cancelled => "cancelled",
            Self::Backend(_) => "backend_failed",
            Self::Transport(_) => "transport_failed",
            Self::Vault(_) => "vault_failed",
            Self::Io(_) => "io_failed",
        }
    }
}

/// Anti-bot stealth level forwarded to `PinchTab` `instanceDefaults.stealthLevel`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StealthLevel {
    /// Lightweight default Chromium stealth flags.
    #[default]
    Light,
    /// Full JavaScript/UA Client Hints stealth posture.
    Full,
    /// Minimal stealth (disabled).
    None,
}

impl StealthLevel {
    /// Canonical wire string accepted by `PinchTab` configuration.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Full => "full",
            Self::None => "none",
        }
    }
}

/// Operational limits and memory/payload safety caps for [`BrowserConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLimits {
    /// Maximum tabs allowed in the shared ephemeral pool (default `20`).
    pub max_pool_tabs: usize,
    /// Maximum concurrent dedicated isolated ephemeral Chrome instances (default `2`).
    pub max_ephemeral_instances: usize,
    /// Idle timeout before stopping an empty shared ephemeral pool instance (`0` disables).
    pub pool_idle_secs: u64,
    /// Idle timeout before hibernating an idle persistent profile instance (`0` disables).
    pub profile_idle_secs: u64,
    /// Maximum inline UTF-8 byte length for text/ARIA snapshots.
    pub max_inline_snapshot_bytes: usize,
    /// Maximum UTF-8 byte length for `BeforeInfer` `Zone 3A` tab summary injection.
    pub max_before_infer_bytes: usize,
    /// Maximum upload blob size in bytes (`0` uses backend default).
    pub max_upload_bytes: u64,
    /// Maximum download blob size in bytes (`0` uses backend default).
    pub max_download_bytes: u64,
}

impl Default for BrowserLimits {
    fn default() -> Self {
        Self {
            max_pool_tabs: DEFAULT_MAX_POOL_TABS,
            max_ephemeral_instances: DEFAULT_MAX_EPHEMERAL_INSTANCES,
            pool_idle_secs: DEFAULT_POOL_IDLE_SECS,
            profile_idle_secs: DEFAULT_PROFILE_IDLE_SECS,
            max_inline_snapshot_bytes: DEFAULT_MAX_INLINE_SNAPSHOT_BYTES,
            max_before_infer_bytes: DEFAULT_MAX_BEFORE_INFER_BYTES,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            max_download_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
        }
    }
}

/// Top-level runtime configuration for [`crate::BrowserManager`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone)]
pub struct BrowserConfig {
    /// Registered capability group name (default `"browser"`).
    pub group: String,
    /// Optional Control Plane namespace served by this browser node (e.g. `Some("browser")` or
    /// `Some("browser-macbook")`). `None` runs as a capability-only node without registering any
    /// Control Plane namespace.
    pub control_namespace: Option<String>,
    /// Optional Foreground `Zone 0B` claim override.
    pub claim: Option<String>,
    /// Root data directory (`BrowserLayout` root: master key, vault, profiles, pinchtab state).
    pub data_dir: PathBuf,
    /// Optional explicit path to the 32-byte root master key file (`0400`/`0600`).
    pub master_key_file: Option<PathBuf>,
    /// Path or executable name for the pinned `pinchtab` binary (default `"pinchtab"`).
    pub pinchtab_bin: PathBuf,
    /// Optional explicit Chromium/Chrome binary path passed to `PinchTab` `browser.binary`.
    pub chrome_bin: Option<PathBuf>,
    /// Optional external CDP WebSocket URL for `--attach-cdp` mode.
    pub attach_cdp_url: Option<String>,
    /// Explicitly enable `inspect(kind="eval")` JavaScript evaluation (default `false`).
    pub allow_eval: bool,
    /// Explicitly enable `PinchTab` `security.allowScreencast` for future Live View seams (default `false`).
    pub allow_screencast: bool,
    /// Explicitly permit `http://` loopback targets during `fill_secret` (integration tests only; default `false`).
    pub allow_loopback_http_secrets: bool,
    /// Explicit internal host/port allowlist (e.g. `["oms-workspace:3000-9999"]`).
    pub allow_internal_hosts: Vec<String>,
    /// Configured `oms` gateway endpoints unconditionally forbidden from browser navigation/downloads.
    pub forbidden_oms_endpoints: Vec<String>,
    /// Chromium stealth posture (default `StealthLevel::Light`).
    pub stealth_level: StealthLevel,
    /// Pass `--no-sandbox` to Chromium inside unprivileged containers without user namespaces.
    pub chromium_no_sandbox: bool,
    /// Optional override for supervised `PinchTab` startup health timeout (`None` uses the 15s default).
    pub startup_timeout: Option<Duration>,
    /// Operational limits and hibernation timeouts.
    pub limits: BrowserLimits,
}

impl fmt::Debug for BrowserConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserConfig")
            .field("group", &self.group)
            .field("control_namespace", &self.control_namespace)
            .field("data_dir", &self.data_dir)
            .field("has_master_key_file", &self.master_key_file.is_some())
            .field("pinchtab_bin", &self.pinchtab_bin)
            .field("chrome_bin", &self.chrome_bin)
            .field("attach_cdp_url", &self.attach_cdp_url)
            .field("allow_eval", &self.allow_eval)
            .field("allow_screencast", &self.allow_screencast)
            .field("allow_internal_hosts", &self.allow_internal_hosts)
            .field("stealth_level", &self.stealth_level)
            .field("startup_timeout", &self.startup_timeout)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl BrowserConfig {
    /// Creates a [`BrowserConfig`] rooted at `data_dir` with secure production defaults.
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            group: DEFAULT_BROWSER_GROUP.to_owned(),
            control_namespace: Some(DEFAULT_BROWSER_CONTROL_NAMESPACE.to_owned()),
            claim: None,
            data_dir: data_dir.into(),
            master_key_file: None,
            pinchtab_bin: PathBuf::from("pinchtab"),
            chrome_bin: None,
            attach_cdp_url: None,
            allow_eval: false,
            allow_screencast: false,
            allow_loopback_http_secrets: false,
            allow_internal_hosts: Vec::new(),
            forbidden_oms_endpoints: Vec::new(),
            stealth_level: StealthLevel::Light,
            chromium_no_sandbox: false,
            startup_timeout: None,
            limits: BrowserLimits::default(),
        }
    }
}

// ── Shared Tool & Control DTOs ───────────────────────────────────────────────────────────────

/// Tab execution status reported across tool responses, `BeforeInfer`, and `browser.tab.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TabStatus {
    /// Ready for agent and operator actions.
    Active,
    /// Locked for human takeover (`409 tab_paused_handoff` on agent actions).
    PausedHandoff {
        /// Human-readable reason for handoff pause.
        reason: String,
    },
}

impl TabStatus {
    /// Returns `true` when this tab is currently paused for human handoff.
    #[inline]
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        matches!(self, Self::PausedHandoff { .. })
    }
}

/// Summary of a single caller-owned browser tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSummary {
    /// Backend-assigned tab identifier.
    pub tab_id: String,
    /// Owning canonical actor label (`"bot:<id>"` or `"foreground"`).
    pub owner: String,
    /// Named persistent profile when backed by a profile, or `None` for ephemeral browsing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// `true` when backed by a dedicated per-Bot isolated ephemeral instance.
    #[serde(default)]
    pub isolated: bool,
    /// `true` when this tab is the caller's current default active tab.
    #[serde(default)]
    pub active: bool,
    /// Live tab status (`active` or `paused_handoff`).
    pub status: TabStatus,
    /// Latest known page title.
    #[serde(default)]
    pub title: String,
    /// Latest known page URL.
    #[serde(default)]
    pub url: String,
}

/// Request arguments for the `open` tool.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct OpenRequest {
    /// Optional HTTP(S) URL to navigate to.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional named persistent profile (e.g. `"work"`).
    #[serde(default)]
    pub profile: Option<String>,
    /// Optional existing tab ID to focus, navigate, or close.
    #[serde(default)]
    pub tab: Option<String>,
    /// When `true`, opens a fresh tab instead of reusing the caller's active tab.
    #[serde(default)]
    pub new_tab: bool,
    /// When `true` (and `profile` is omitted), binds a dedicated isolated ephemeral Chrome instance.
    #[serde(default)]
    pub isolated: bool,
    /// When `true`, closes `tab` (or the caller's active tab if omitted).
    #[serde(default)]
    pub close: bool,
}

/// Response returned by the `open` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenResponse {
    /// Active or newly opened tab ID (`None` when all tabs were closed or none exist).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    /// Named persistent profile backing `tab_id`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// `true` when `tab_id` runs in an isolated ephemeral instance.
    #[serde(default)]
    pub isolated: bool,
    /// Current URL of `tab_id`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Current title of `tab_id`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// `true` when `tab_id` is currently paused for human handoff.
    #[serde(default)]
    pub handoff_paused: bool,
    /// All tabs currently owned by this caller.
    pub tabs: Vec<TabSummary>,
}

/// Observation mode for the `snapshot` tool.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode {
    /// Compact interactive accessibility tree with stable `e0`/`e1` refs.
    #[default]
    Interactive,
    /// Complete accessibility tree.
    Full,
    /// Extracted readable page text.
    Text,
    /// Raw JPEG/PNG screenshot uploaded to `BlobStore` and attached as `Part::Blob`.
    Screenshot,
    /// Paired same-epoch screenshot `Part::Blob` plus interactive ARIA tree.
    Capture,
    /// Current page rendered as PDF uploaded to `BlobStore` and attached as `Part::Blob`.
    Pdf,
}

/// Request arguments for the `snapshot` tool.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SnapshotRequest {
    /// Target tab ID (defaults to caller's active tab).
    #[serde(default)]
    pub tab: Option<String>,
    /// Observation mode (default `interactive`).
    #[serde(default)]
    pub mode: SnapshotMode,
    /// Return only changes since the previous snapshot (`interactive`/`full`).
    #[serde(default)]
    pub diff: bool,
    /// Optional CSS selector scoping snapshot or screenshot.
    #[serde(default)]
    pub selector: Option<String>,
    /// Capture full scrollable document when supported (`screenshot`/`capture`).
    #[serde(default)]
    pub full_page: bool,
    /// Optional JPEG quality (`1..=100`, default `75`).
    #[serde(default)]
    pub quality: Option<u8>,
}

/// Indirect prompt-injection warning metadata surfaced from `PinchTab` `X-Idpi-*` headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdpiNotice {
    /// Matched rule pattern identifier, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Human-readable IDPI warning detail.
    pub warning: String,
}

/// Structured JSON metadata accompanying `snapshot` responses (image/PDF blobs attach as `Part::Blob`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotResponse {
    /// Inspected tab ID.
    pub tab_id: String,
    /// Observation mode executed.
    pub mode: SnapshotMode,
    /// Live page URL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Live page title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Compact text/ARIA snapshot body (when applicable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// `true` when `content` was truncated to `max_inline_snapshot_bytes`.
    #[serde(default)]
    pub truncated: bool,
    /// Uploaded `BlobId` for `screenshot`, `capture`, or `pdf` modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<String>,
    /// MIME type of uploaded blob, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Size in bytes of uploaded blob, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Optional IDPI threat warning surfaced by backend content scanning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idpi_warning: Option<IdpiNotice>,
}

/// Post-action snapshot option on `act`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapAfter {
    /// Do not append a snapshot after actions complete.
    #[default]
    None,
    /// Append an incremental `diff=true` interactive snapshot after actions complete.
    Diff,
    /// Append a full `interactive` snapshot after actions complete.
    Interactive,
}

/// Which credential field to inject during `act(op="fill_secret")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretField {
    /// Inject the stored username.
    Username,
    /// Inject the stored password.
    Password,
    /// Compute and inject the current 6-digit RFC 6238 TOTP code.
    Totp,
}

/// Mouse button for coordinate mouse actions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    /// Primary left mouse button.
    #[default]
    Left,
    /// Secondary right mouse button.
    Right,
    /// Middle mouse button.
    Middle,
}

/// Single step inside `act(steps=[...])`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActStep {
    /// Click an element by snapshot ref or selector.
    Click {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Double-click an element by snapshot ref or selector.
    Dblclick {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Hover over an element.
    Hover {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Focus an element.
    Focus {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Directly set an input value.
    Fill {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        text: String,
    },
    /// Type text via keystroke events into an element or current focus.
    Type {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        text: String,
    },
    /// Insert UTF-8 / CJK / emoji text directly at current focus (IME-safe `keyboard-inserttext`).
    InsertText {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        text: String,
    },
    /// Press a key or chord (e.g. `"Enter"`, `"Control+a"`).
    Press {
        key: String,
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Select an option in a `<select>` element.
    Select {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        value: String,
    },
    /// Check a checkbox or radio button.
    Check {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Uncheck a checkbox.
    Uncheck {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
    },
    /// Scroll the page or an element by pixel deltas.
    Scroll {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        delta_x: i32,
        #[serde(default)]
        delta_y: i32,
    },
    /// Pause for a duration or wait for one selector, text or URL condition.
    Wait {
        #[serde(default)]
        ms: Option<u64>,
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        url: Option<String>,
    },
    /// Navigate back in tab history.
    Back,
    /// Navigate forward in tab history.
    Forward,
    /// Accept or dismiss a JavaScript alert/confirm/prompt dialog.
    Dialog {
        accept: bool,
        #[serde(default)]
        prompt_text: Option<String>,
    },
    /// Low-level coordinate mouse action (`move`, `down`, `up`, `wheel`).
    Mouse {
        action: String,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        delta_x: Option<f64>,
        #[serde(default)]
        delta_y: Option<f64>,
    },
    /// Download a `BlobId` from `BlobStore` and attach it to a `<input type="file">`.
    UploadBlob {
        blob_id: String,
        selector: String,
        #[serde(default)]
        filename: Option<String>,
        #[serde(default)]
        preserve_name: bool,
    },
    /// Inject a domain-bound credential or live TOTP code without exposing plaintext to the LLM.
    FillSecret {
        #[serde(default)]
        r#ref: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        credential: String,
        field: SecretField,
    },
}

#[cfg(feature = "host")]
impl ActStep {
    pub(crate) const fn operation(&self) -> &'static str {
        match self {
            Self::Click { .. } => "click",
            Self::Dblclick { .. } => "dblclick",
            Self::Hover { .. } => "hover",
            Self::Focus { .. } => "focus",
            Self::Fill { .. } => "fill",
            Self::Type { .. } => "type",
            Self::InsertText { .. } => "insert_text",
            Self::Press { .. } => "press",
            Self::Select { .. } => "select",
            Self::Check { .. } => "check",
            Self::Uncheck { .. } => "uncheck",
            Self::Scroll { .. } => "scroll",
            Self::Wait { .. } => "wait",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Dialog { .. } => "dialog",
            Self::Mouse { .. } => "mouse",
            Self::UploadBlob { .. } => "upload_blob",
            Self::FillSecret { .. } => "fill_secret",
        }
    }
}

/// Request arguments for the `act` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActRequest {
    /// Target tab ID (defaults to caller's active tab).
    #[serde(default)]
    pub tab: Option<String>,
    /// Ordered sequence of browser interaction steps.
    pub steps: Vec<ActStep>,
    /// Optional snapshot mode appended after executing `steps`.
    #[serde(default)]
    pub snap_after: SnapAfter,
}

/// Outcome of one executed `act` step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActStepOutcome {
    /// Zero-based step index.
    pub index: usize,
    /// Operation name (never contains secret plaintext).
    pub op: String,
    /// `true` when the step was acknowledged. A click does not prove a purchase or submission.
    pub ok: bool,
    /// Optional non-secret detail or error message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Response returned by the `act` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActResponse {
    /// Acted tab ID.
    pub tab_id: String,
    /// Per-step execution receipts.
    pub results: Vec<ActStepOutcome>,
    /// Any popup/new tab IDs opened during this call and claimed by the acting caller.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_tab_ids: Vec<String>,
    /// Refreshed caller-owned tab summary when popups or URL changes occurred.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<TabSummary>,
    /// Non-fatal observation failures after the requested steps completed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Optional post-action snapshot when `snap_after != SnapAfter::None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotResponse>,
}

/// Request arguments for the `download` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRequest {
    /// HTTP(S) URL to fetch using the tab's authenticated session.
    pub url: String,
    /// Optional target tab ID providing session cookies (defaults to caller's active tab).
    #[serde(default)]
    pub tab: Option<String>,
    /// Optional filename recorded in `BlobStore`.
    #[serde(default)]
    pub name: Option<String>,
}

/// Response returned by the `download` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadResponse {
    /// Content-addressed `BlobId` uploaded to `oms`.
    pub blob_id: String,
    /// Resolved filename metadata.
    pub name: String,
    /// Detected or server-reported MIME type.
    pub mime: String,
    /// Exact byte size uploaded.
    pub size_bytes: u64,
    /// Source URL downloaded.
    pub url: String,
}

/// Diagnostic kind for the `inspect` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectKind {
    /// Browser console log entries.
    Console,
    /// Uncaught JavaScript errors.
    Errors,
    /// Captured network requests.
    Network,
    /// Gated JavaScript evaluation (requires `--allow-eval`).
    Eval,
}

/// Request arguments for the `inspect` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectRequest {
    /// Target tab ID (defaults to caller's active tab).
    #[serde(default)]
    pub tab: Option<String>,
    /// Diagnostic query kind.
    pub kind: InspectKind,
    /// JavaScript expression when `kind = "eval"`.
    #[serde(default)]
    pub expr: Option<String>,
    /// Optional filter substring for console/network queries.
    #[serde(default)]
    pub filter: Option<String>,
}

/// Response returned by the `inspect` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectResponse {
    /// Inspected tab ID.
    pub tab_id: String,
    /// Diagnostic kind executed.
    pub kind: InspectKind,
    /// Structured JSON or wrapped untrusted text output.
    pub data: Value,
}

/// Action verb for the `handoff` tool.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffAction {
    /// Pause the tab for human takeover (`409 tab_paused_handoff` on agent actions).
    #[default]
    Pause,
    /// Query current handoff status.
    Status,
    /// Resume agent automation on the tab.
    Resume,
}

/// Request arguments for the `handoff` tool.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HandoffRequest {
    /// Target tab ID (defaults to caller's active tab).
    #[serde(default)]
    pub tab: Option<String>,
    /// Handoff action (`pause`, `status`, or `resume`; default `pause`).
    #[serde(default)]
    pub action: HandoffAction,
    /// Structured reason label (e.g. `"login"`, `"2fa"`, `"captcha"`, `"payment"`, `"confirm"`).
    #[serde(default)]
    pub reason: Option<String>,
    /// Human-readable message describing what the user needs to do.
    #[serde(default)]
    pub message: Option<String>,
    /// When `true` on `pause` (default `true`), captures and attaches a preview screenshot `Part::Blob`.
    #[serde(default)]
    pub screenshot: Option<bool>,
}

/// Response returned by the `handoff` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffResponse {
    /// Target tab ID.
    pub tab_id: String,
    /// Current tab handoff status.
    pub status: TabStatus,
    /// Live URL of the tab.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Optional human-facing instruction message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Optional preview screenshot `BlobId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_blob_id: Option<String>,
}

// ── Control Plane (`browser.*`) DTOs ─────────────────────────────────────────────────────────

/// Named persistent profile summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfileSummary {
    /// Canonical profile name (e.g. `"work"`).
    pub name: String,
    /// Backend-assigned profile ID, if registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_id: Option<String>,
    /// `true` when this profile currently has a running Chromium instance.
    pub running: bool,
    /// Number of open tabs currently tracked on this profile.
    pub open_tabs: usize,
}

/// Redacted credential summary safe for LLM `Zone B0C`, Control Plane, and CLI output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialSummary {
    /// Stable credential handle (e.g. `"github_work"`).
    pub id: String,
    /// Exact or `*.example.com` HTTPS domain patterns permitted to receive this credential.
    pub domains: Vec<String>,
    /// `true` when an RFC 6238 TOTP secret is configured for `field = "totp"`.
    pub has_totp: bool,
    /// Last modification Unix timestamp in milliseconds.
    pub updated_at_ms: i64,
}

/// Request payload for `browser.credential.set` (redacted `Debug`, never logs secrets).
#[derive(Clone, Serialize, Deserialize)]
pub struct CredentialSetRequest {
    /// Stable credential handle (lowercase ASCII `[a-z0-9_-]`, `1..=64` chars).
    pub id: String,
    /// One or more allowed domain patterns (e.g. `["github.com", "*.github.com"]`).
    pub domains: Vec<String>,
    /// Stored login username.
    pub username: String,
    /// Stored login password (write-only; never echoed).
    pub password: String,
    /// Optional Base32 RFC 6238 TOTP secret (write-only; never echoed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp_secret: Option<String>,
}

impl fmt::Debug for CredentialSetRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialSetRequest")
            .field("id", &self.id)
            .field("domains", &self.domains)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field(
                "totp_secret",
                &self.totp_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Request payload for `browser.credential.delete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialDeleteRequest {
    /// Credential handle to remove.
    pub id: String,
}

/// Response payload for `browser.credential.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialListReport {
    /// Sorted redacted credential summaries.
    pub credentials: Vec<CredentialSummary>,
}

/// Request payload for `browser.profile.create` and `browser.profile.delete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProfileRequest {
    /// Canonical profile name (`[a-z0-9][a-z0-9_-]{0,47}`).
    pub name: String,
}

/// Response payload for `browser.profile.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProfileListReport {
    /// Known persistent named profiles.
    pub profiles: Vec<BrowserProfileSummary>,
}

/// Request payload for `browser.tab.list`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct BrowserTabListRequest {
    /// Optional filter by owning actor label (e.g. `"bot:b_123"`).
    #[serde(default)]
    pub owner: Option<String>,
    /// Optional filter by profile name.
    #[serde(default)]
    pub profile: Option<String>,
}

/// Response payload for `browser.tab.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabListReport {
    /// Matching open tabs.
    pub tabs: Vec<TabSummary>,
}

/// Request payload for `browser.tab.close`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct BrowserTabCloseRequest {
    /// Close a specific tab ID.
    #[serde(default)]
    pub tab_id: Option<String>,
    /// Close all tabs owned by this actor label.
    #[serde(default)]
    pub owner: Option<String>,
    /// Close all open tabs across all owners.
    #[serde(default)]
    pub all: bool,
}

/// Response payload for `browser.tab.close`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabCloseReport {
    /// Tab IDs closed.
    pub closed: Vec<String>,
}

/// Request payload for `browser.tab.input` (operator/Workbench direct mouse & keyboard input).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTabInputRequest {
    /// Target tab ID.
    pub tab_id: String,
    /// Input steps (typically `mouse`, `insert_text`, `press`, `scroll`).
    pub steps: Vec<ActStep>,
}

/// Request payload for `browser.handoff.pause` and `browser.handoff.resume`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserHandoffControlRequest {
    /// Target tab ID.
    pub tab_id: String,
    /// Optional pause reason (used by `browser.handoff.pause`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Encrypted saved state summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserStateSummary {
    /// Saved state name.
    pub name: String,
    /// Optional file size or metadata reported by backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Whether the state file is encrypted at rest.
    #[serde(default)]
    pub encrypted: bool,
}

/// Request payload for `browser.state.save` and `browser.state.load`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStateRequest {
    /// Logical state snapshot name.
    pub name: String,
    /// Target tab ID to save from or restore into.
    pub tab_id: String,
}

/// Request payload for `browser.state.delete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStateDeleteRequest {
    /// Saved state snapshot name to delete.
    pub name: String,
}

/// Response payload for `browser.state.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStateListReport {
    /// Saved encrypted states.
    pub states: Vec<BrowserStateSummary>,
}

/// Top-level runtime status report returned by `browser.status`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStatusReport {
    /// Registered capability group name.
    pub group: String,
    /// Backend engine identifier (e.g. `"pinchtab"`).
    pub backend: String,
    /// Whether the supervised backend server is healthy.
    pub backend_healthy: bool,
    /// Reported backend version string, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_version: Option<String>,
    /// `true` when `inspect(kind="eval")` is enabled.
    pub allow_eval: bool,
    /// `true` when `WS /screencast` is enabled on the backend.
    pub allow_screencast: bool,
    /// Stealth posture active on launched instances.
    pub stealth_level: StealthLevel,
    /// Whether the shared ephemeral pool Chrome instance is currently running.
    pub ephemeral_pool_running: bool,
    /// Number of running isolated ephemeral Chrome instances.
    pub isolated_instances_running: usize,
    /// Number of running named persistent profile instances.
    pub profile_instances_running: usize,
    /// Total open tabs currently tracked across all actors.
    pub open_tabs: usize,
    /// Number of tabs currently paused for human handoff.
    pub paused_handoff_tabs: usize,
    /// Number of credentials stored in the encrypted vault.
    pub credentials_count: usize,
    /// Known persistent profiles.
    pub profiles: Vec<BrowserProfileSummary>,
}

/// Maximum length of a canonical named profile, credential handle, or state snapshot identifier.
pub const MAX_IDENTIFIER_LEN: usize = 48;

/// Validates a safe lowercase slug (`[a-z0-9][a-z0-9_-]{0,47}`, no path traversal).
pub fn validate_identifier(raw: &str, kind: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() || trimmed.len() > MAX_IDENTIFIER_LEN {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': expected 1..={MAX_IDENTIFIER_LEN} lowercase ASCII [a-z0-9_-]"
        )));
    }
    let bytes = trimmed.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': must start with lowercase letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid {kind} name '{raw}': only lowercase ASCII letters, digits, '-' and '_' are allowed"
        )));
    }
    Ok(())
}

/// Validates a domain pattern stored on a credential (`example.com`, `*.example.com`, or
/// loopback `localhost`/`127.0.0.1` for local development/testing).
pub fn validate_domain_pattern(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid domain pattern '{raw}'"
        )));
    }
    if trimmed == "*" || trimmed == "*." {
        return Err(BrowserError::InvalidArgument(
            "wildcard '*' alone is forbidden on credentials".to_owned(),
        ));
    }
    if let Some(suffix) = trimmed.strip_prefix("*.") {
        if suffix.is_empty() || !suffix.contains('.') || suffix.contains('*') {
            return Err(BrowserError::InvalidArgument(format!(
                "invalid wildcard domain pattern '{raw}' (expected '*.example.com')"
            )));
        }
    } else if trimmed.contains('*') {
        return Err(BrowserError::InvalidArgument(format!(
            "invalid wildcard placement in domain pattern '{raw}'"
        )));
    }
    Ok(trimmed)
}

/// Validates the syntax of an RFC 4648 Base32 TOTP secret (ignoring whitespace, `-`, and `=`).
///
/// Matches `vault::generate_totp_sha1_base32` decoding rules so client-side interactive prompts
/// fail fast with exact feedback before sending RPCs to `oms-ext-browser`.
pub fn validate_totp_base32(raw: &str) -> Result<()> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-' && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "TOTP secret must not be empty".to_owned(),
        ));
    }
    if !cleaned
        .bytes()
        .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
    {
        return Err(BrowserError::InvalidArgument(
            "invalid Base32 TOTP secret: expected letters A-Z and digits 2-7".to_owned(),
        ));
    }
    // RFC 4648 unpadded Base32 length mod 8 cannot be 1, 3, or 6, and must yield at least 1 byte.
    if cleaned.len() < 2 || matches!(cleaned.len() % 8, 1 | 3 | 6) {
        return Err(BrowserError::InvalidArgument(
            "invalid Base32 TOTP secret length".to_owned(),
        ));
    }
    Ok(())
}
