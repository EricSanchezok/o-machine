// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Internal backend abstraction (`BrowserBackend`) isolating `extensions/browser` from any
//! specific upstream browser engine (`PinchTab` HTTP server, future direct CDP, or test doubles).

#[cfg(feature = "host")]
pub(crate) mod pinchtab;

use async_trait::async_trait;
use bytes::Bytes;
use proto::Value;
use sdk::CancelToken;

use crate::contract::{
    BrowserStateSummary, IdpiNotice, InspectKind, Result, SnapshotMode, TabStatus,
};

/// Health snapshot reported by the underlying browser engine.
#[derive(Debug, Clone)]
pub struct BackendHealth {
    /// Engine identifier (e.g. `"pinchtab"`).
    pub backend: String,
    /// Whether the engine is currently reachable and healthy.
    pub healthy: bool,
    /// Engine version string when reported.
    pub version: Option<String>,
}

/// Profile descriptor returned by the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendProfile {
    /// Backend-assigned profile ID.
    pub id: String,
    /// Canonical profile name.
    pub name: String,
}

/// Running browser instance descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInstance {
    /// Backend-assigned instance ID.
    pub id: String,
    /// Optional profile name bound to this instance.
    pub profile: Option<String>,
    /// Instance status string (e.g. `"running"`).
    pub status: String,
}

/// Live tab metadata reported by the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendTab {
    /// Backend-assigned tab ID.
    pub tab_id: String,
    /// Current top-level page URL.
    pub url: String,
    /// Current page title.
    pub title: String,
}

/// Live origin metadata queried immediately prior to `fill_secret` injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTabOrigin {
    /// Top-level tab URL.
    pub tab_url: String,
    /// Active frame URL when scoped inside an iframe (`None` for top frame).
    pub frame_url: Option<String>,
}

/// Raw snapshot result returned by `BrowserBackend::snapshot`.
#[derive(Debug, Clone)]
pub struct BackendSnapshot {
    /// Live page URL.
    pub url: String,
    /// Live page title.
    pub title: String,
    /// Text or compact ARIA representation, if requested.
    pub content: Option<String>,
    /// Raw image or PDF binary bytes (for `screenshot`, `capture`, or `pdf`).
    pub binary: Option<(Bytes, String)>,
    /// Optional IDPI warning header extracted from backend response.
    pub idpi_warning: Option<IdpiNotice>,
}

/// Raw authenticated download payload returned by `BrowserBackend::download`.
#[derive(Debug, Clone)]
pub struct BackendDownload {
    /// Raw downloaded bytes.
    pub bytes: Bytes,
    /// Optional MIME type reported by the remote server.
    pub content_type: Option<String>,
    /// Optional filename derived from `Content-Disposition` or URL path.
    pub filename: Option<String>,
}

/// Upload payload supplied to `BrowserBackend::upload`.
#[derive(Debug, Clone)]
pub enum BackendUploadSource {
    /// Zero-disk inline `data:<mime>;base64,...` data URI.
    DataUri(String),
    /// Relative path inside `<pinchtab>/uploads/` (caller owns RAII cleanup).
    RelativePath(String),
}

/// Outcome of a single backend action or macro step.
#[derive(Debug, Clone)]
pub struct BackendActionResult {
    /// `true` when the backend reported success.
    pub ok: bool,
    /// Optional non-secret detail or error message.
    pub detail: Option<String>,
}

/// Internal pluggable browser engine contract implemented by `PinchTabBackend` and unit mocks.
#[async_trait]
pub trait BrowserBackend: Send + Sync {
    /// Backend engine label (e.g. `"pinchtab"`).
    fn kind(&self) -> &'static str;

    /// Checks live backend health.
    async fn health(&self, cancel: &CancelToken) -> Result<BackendHealth>;

    /// Lists known persistent profiles.
    async fn list_profiles(&self, cancel: &CancelToken) -> Result<Vec<BackendProfile>>;

    /// Creates a named persistent profile.
    async fn create_profile(&self, name: &str, cancel: &CancelToken) -> Result<BackendProfile>;

    /// Deletes a named persistent profile.
    async fn delete_profile(&self, name: &str, cancel: &CancelToken) -> Result<()>;

    /// Starts a headless browser instance (ephemeral when `profile` is `None`).
    async fn start_instance(
        &self,
        profile: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<BackendInstance>;

    /// Attaches to an external CDP WebSocket URL (optional `--attach-cdp` mode).
    async fn attach_cdp(&self, cdp_url: &str, cancel: &CancelToken) -> Result<BackendInstance>;

    /// Stops a running browser instance.
    async fn stop_instance(&self, instance_id: &str, cancel: &CancelToken) -> Result<()>;

    /// Lists currently running browser instances.
    async fn list_instances(&self, cancel: &CancelToken) -> Result<Vec<BackendInstance>>;

    /// Opens a new tab in `instance_id` optionally navigating to `url`.
    async fn open_tab(
        &self,
        instance_id: &str,
        url: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<BackendTab>;

    /// Closes a tab by ID.
    async fn close_tab(&self, tab_id: &str, cancel: &CancelToken) -> Result<()>;

    /// Lists open tabs belonging to `instance_id`.
    async fn list_tabs(&self, instance_id: &str, cancel: &CancelToken) -> Result<Vec<BackendTab>>;

    /// Navigates `tab_id` to `url`.
    async fn navigate(&self, tab_id: &str, url: &str, cancel: &CancelToken) -> Result<BackendTab>;

    /// Queries live top-level and active-frame URLs for fail-closed `fill_secret` checks.
    async fn live_origin(&self, tab_id: &str, cancel: &CancelToken) -> Result<LiveTabOrigin>;

    /// Captures an ARIA tree, diff, text extract, screenshot, paired capture, or PDF.
    #[allow(clippy::too_many_arguments)]
    async fn snapshot(
        &self,
        tab_id: &str,
        mode: SnapshotMode,
        diff: bool,
        selector: Option<&str>,
        full_page: bool,
        quality: Option<u8>,
        cancel: &CancelToken,
    ) -> Result<BackendSnapshot>;

    /// Executes a single serialized action payload on `tab_id`.
    async fn action(
        &self,
        tab_id: &str,
        action_json: Value,
        cancel: &CancelToken,
    ) -> Result<BackendActionResult>;

    /// Executes a contiguous batch of non-secret actions atomically via `POST /macro`.
    async fn macro_steps(
        &self,
        tab_id: &str,
        steps_json: Vec<Value>,
        cancel: &CancelToken,
    ) -> Result<Vec<BackendActionResult>>;

    /// Uploads a file payload into `<input type="file">` matching `selector` on `tab_id`.
    async fn upload(
        &self,
        tab_id: &str,
        selector: &str,
        source: BackendUploadSource,
        cancel: &CancelToken,
    ) -> Result<()>;

    /// Fetches `url` using `tab_id`'s authenticated browser session and returns raw bytes.
    async fn download(
        &self,
        tab_id: &str,
        url: &str,
        cancel: &CancelToken,
    ) -> Result<BackendDownload>;

    /// Runs runtime diagnostic inspection (`console`, `errors`, `network`, or gated `eval`).
    async fn inspect(
        &self,
        tab_id: &str,
        kind: InspectKind,
        expr: Option<&str>,
        filter: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Value>;

    /// Marks `tab_id` as `paused_handoff` blocking agent actions with `409 tab_paused_handoff`.
    async fn handoff_pause(
        &self,
        tab_id: &str,
        reason: &str,
        cancel: &CancelToken,
    ) -> Result<TabStatus>;

    /// Queries handoff status for `tab_id`.
    async fn handoff_status(&self, tab_id: &str, cancel: &CancelToken) -> Result<TabStatus>;

    /// Resumes agent automation on `tab_id`.
    async fn handoff_resume(&self, tab_id: &str, cancel: &CancelToken) -> Result<TabStatus>;

    /// Clears cookies across the instance hosting `tab_id` (used when ephemeral pool empties).
    async fn clear_cookies(&self, tab_id: &str, cancel: &CancelToken) -> Result<()>;

    /// Lists encrypted saved browser states.
    async fn state_list(&self, cancel: &CancelToken) -> Result<Vec<BrowserStateSummary>>;

    /// Saves encrypted state from `tab_id` under `name`.
    async fn state_save(&self, tab_id: &str, name: &str, cancel: &CancelToken) -> Result<()>;

    /// Restores encrypted state `name` into `tab_id`.
    async fn state_load(&self, tab_id: &str, name: &str, cancel: &CancelToken) -> Result<()>;

    /// Deletes encrypted saved state `name`.
    async fn state_delete(&self, name: &str, cancel: &CancelToken) -> Result<()>;

    /// Gracefully shuts down the supervised backend process and all child browsers.
    async fn shutdown(&self);
}
