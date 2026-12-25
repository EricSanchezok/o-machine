// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-Bot session scheduler (`SessionManager`), three-tier instance lifecycle (shared
//! ephemeral pool, isolated ephemeral instances, lazy auto-hibernating persistent profiles),
//! popup attribution, ordered credential injection, and `BeforeInfer` `Zone 3A`
//! live tab rendering.

mod actions;
mod diagnostics;
mod lifecycle;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use proto::Actor;
use proto::event::Part;
use sdk::CancelToken;
use tokio::sync::Mutex;
use tracing::warn;

use crate::backend::{BackendTab, BrowserBackend};
use crate::blob_bridge::{BlobBridge, resolve_download_mime};
use crate::contract::{
    BrowserConfig, BrowserError, BrowserHandoffControlRequest, BrowserProfileSummary,
    BrowserStateDeleteRequest, BrowserStateListReport, BrowserStateRequest, BrowserStatusReport,
    BrowserTabCloseReport, BrowserTabCloseRequest, BrowserTabListReport, BrowserTabListRequest,
    CredentialDeleteRequest, CredentialListReport, CredentialSetRequest, CredentialSummary,
    DEFAULT_BROWSER_CONTROL_NAMESPACE, DownloadRequest, DownloadResponse, HandoffAction,
    HandoffRequest, HandoffResponse, OpenRequest, OpenResponse, Result, SnapshotMode,
    SnapshotRequest, SnapshotResponse, TabStatus, TabSummary,
};
use crate::layout::{BrowserLayout, validate_identifier};
use crate::security::{SecurityPolicy, bounded_web_content};
use crate::vault::BrowserCredentialVault;

/// Logical key identifying a managed browser instance slot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum InstanceKey {
    /// Shared anonymous Chrome instance for unauthenticated public browsing (`tab`-isolated only).
    EphemeralPool,
    /// Dedicated per-actor isolated ephemeral Chrome instance (`isolated: true`).
    Isolated(String),
    /// Named persistent Chromium profile (`profiles/<name>/`).
    Profile(String),
    /// Externally attached Chrome CDP instance (`--attach-cdp`).
    Attached,
}

impl InstanceKey {
    fn profile_name(&self) -> Option<&str> {
        match self {
            Self::Profile(name) => Some(name.as_str()),
            _ => None,
        }
    }

    const fn is_isolated(&self) -> bool {
        matches!(self, Self::Isolated(_))
    }

    const fn is_shared_pool(&self) -> bool {
        matches!(self, Self::EphemeralPool)
    }
}

#[derive(Debug, Clone)]
struct InstanceEntry {
    instance_id: String,
    // The same lock serializes operations and guards the idle timestamp.
    last_used: Arc<Mutex<Instant>>,
}

#[derive(Debug, Clone)]
struct OwnedTab {
    tab_id: String,
    owner: String,
    instance_key: InstanceKey,
    instance_id: String,
    status: TabStatus,
    refs_current: bool,
    url: String,
    title: String,
}

#[derive(Debug, Default)]
struct ActorTabs {
    active_tab: Option<String>,
    tab_order: Vec<String>,
}

#[derive(Debug, Default)]
struct SessionTable {
    instances: BTreeMap<InstanceKey, InstanceEntry>,
    tabs: BTreeMap<String, OwnedTab>,
    actors: BTreeMap<String, ActorTabs>,
    known_profiles: BTreeSet<String>,
}

/// Summary returned by [`SessionManager::sweep_idle`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IdleSweepReport {
    /// Logical instance descriptions stopped during hibernation sweep.
    pub stopped_instances: Vec<String>,
}

/// Coordinates browser instances, per-Actor tab ownership, `fill_secret` origin enforcement,
/// `BlobStore` transfers, idle hibernation, and `BeforeInfer` `Zone 3A` tab context rendering.
pub struct SessionManager {
    backend: Arc<dyn BrowserBackend>,
    vault: Arc<BrowserCredentialVault>,
    layout: BrowserLayout,
    security: SecurityPolicy,
    config: BrowserConfig,
    state: RwLock<SessionTable>,
    instance_start_lock: Mutex<()>,
}

impl std::fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionManager")
            .field("backend", &self.backend.kind())
            .field("group", &self.config.group)
            .finish_non_exhaustive()
    }
}

impl SessionManager {
    /// Creates a [`SessionManager`] wired to `backend`, `vault`, `layout`, and `config`.
    pub fn new(
        backend: Arc<dyn BrowserBackend>,
        vault: Arc<BrowserCredentialVault>,
        layout: BrowserLayout,
        config: BrowserConfig,
    ) -> Result<Self> {
        let security = SecurityPolicy::new(
            &config.allow_internal_hosts,
            &config.forbidden_oms_endpoints,
            config.allow_loopback_http_secrets,
        )?;
        Ok(Self {
            backend,
            vault,
            layout,
            security,
            config,
            state: RwLock::new(SessionTable::default()),
            instance_start_lock: Mutex::new(()),
        })
    }

    /// Reference to the active [`BrowserConfig`].
    #[inline]
    #[must_use]
    pub const fn config(&self) -> &BrowserConfig {
        &self.config
    }

    /// Reference to the active [`SecurityPolicy`].
    #[inline]
    #[must_use]
    pub const fn security(&self) -> &SecurityPolicy {
        &self.security
    }

    /// Reference to the encrypted [`BrowserCredentialVault`].
    #[inline]
    #[must_use]
    pub fn vault(&self) -> &BrowserCredentialVault {
        &self.vault
    }

    /// Reference to the [`BrowserLayout`].
    #[inline]
    #[must_use]
    pub const fn layout(&self) -> &BrowserLayout {
        &self.layout
    }

    /// Synchronizes known persistent profiles from backend / disk on startup.
    pub async fn sync_known_profiles(&self, cancel: &CancelToken) -> Result<Vec<String>> {
        let mut names = BTreeSet::new();
        if let Ok(entries) = std::fs::read_dir(self.layout.profiles_dir()) {
            for entry in entries.flatten() {
                if entry.path().is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && validate_identifier(name, "profile").is_ok()
                {
                    names.insert(name.to_owned());
                }
            }
        }
        if let Ok(profiles) = self.backend.list_profiles(cancel).await {
            for p in profiles {
                if validate_identifier(&p.name, "profile").is_ok() {
                    names.insert(p.name);
                }
            }
        }
        let mut table = self.write_table();
        table.known_profiles.clone_from(&names);
        Ok(names.into_iter().collect())
    }

    /// Returns cached known persistent profile names for static `Zone B0C` instructions.
    #[must_use]
    pub fn known_profile_names(&self) -> Vec<String> {
        self.read_table().known_profiles.iter().cloned().collect()
    }

    /// Purges stale in-memory instance and tab mappings after an unexpected backend restart.
    pub fn on_backend_restarted(&self) {
        let mut table = self.write_table();
        let dropped_instances = table.instances.len();
        let dropped_tabs = table.tabs.len();
        table.instances.clear();
        table.tabs.clear();
        table.actors.clear();
        if dropped_instances > 0 || dropped_tabs > 0 {
            warn!(
                dropped_instances,
                dropped_tabs, "cleared stale browser session state after backend restart"
            );
        }
    }

    /// Renders compact live `<browser_tabs>` context for `BeforeInfer` (`Zone 3A`) in `< 1 ms`.
    ///
    /// Returns `None` for `Actor::Foreground` or any `Bot` with zero open tabs so non-browsing
    /// turns suffer zero token overhead.
    #[must_use]
    pub fn render_before_infer_tabs(
        &self,
        actor: &Actor,
        remaining_bytes: usize,
    ) -> Option<String> {
        if !actor.is_bot() {
            return None;
        }
        let budget = remaining_bytes.min(self.config.limits.max_before_infer_bytes);
        if budget < 64 {
            return None;
        }

        let owner = actor.label();
        let tabs = self.caller_tab_summaries(&owner);
        if tabs.is_empty() {
            return None;
        }

        let header = match self.config.control_namespace.as_deref() {
            Some(ns) if ns != DEFAULT_BROWSER_CONTROL_NAMESPACE => {
                format!("<browser_tabs instance=\"{ns}\" open=\"{}\">\n", tabs.len())
            }
            _ => format!("<browser_tabs open=\"{}\">\n", tabs.len()),
        };
        if header.len() + BROWSER_TABS_TRUNCATED_CLOSE.len() > budget {
            return None;
        }
        let header_len = header.len();
        let mut out = header;
        for tab in &tabs {
            let active_tag = if tab.active { " [active]" } else { "" };
            let scope_tag = match (&tab.profile, tab.isolated) {
                (Some(p), _) => format!("profile={p}"),
                (None, true) => "isolated".to_owned(),
                (None, false) => "ephemeral".to_owned(),
            };
            let status_tag = match &tab.status {
                TabStatus::Active => "status=active".to_owned(),
                TabStatus::PausedHandoff { reason } => {
                    format!(
                        "status=paused_handoff({})",
                        sanitize_inline_web_metadata(reason)
                    )
                }
            };
            let title = if tab.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                sanitize_inline_web_metadata(&tab.title)
            };
            let url = sanitize_inline_web_metadata(&tab.url);
            let _ = writeln!(
                out,
                "- {}{active_tag} {scope_tag} {status_tag} \"{title}\" {url}",
                tab.tab_id
            );
        }
        out.push_str("</browser_tabs>");
        Some(clamp_browser_tabs_xml(out, header_len, budget))
    }

    // ── Bot Tool Operations ──────────────────────────────────────────────────────────────────

    /// Implements `browser__open`.
    pub async fn open(
        &self,
        actor: &Actor,
        req: OpenRequest,
        cancel: &CancelToken,
    ) -> Result<OpenResponse> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let owner = actor.label();

        // Pure query when no mutation flags are supplied.
        if !req.close
            && !req.new_tab
            && req.url.is_none()
            && req.profile.is_none()
            && req.tab.is_none()
            && !req.isolated
        {
            return Ok(self.build_open_response(&owner, None));
        }

        if let Some(ref raw_url) = req.url {
            let _ = self.security.validate_url(raw_url)?;
        }

        if req.close {
            let target_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
            self.close_single_tab(&target_id, Some(&owner), cancel)
                .await?;
            return Ok(self.build_open_response(&owner, None));
        }

        if let Some(ref tab_id) = req.tab {
            let locked = self.lock_tab(tab_id, Some(&owner), cancel).await?;
            if let Some(ref url) = req.url {
                self.navigate(&locked.tab, url, cancel).await?;
            }
            self.set_active_tab(&owner, tab_id);
            return Ok(self.build_open_response(&owner, Some(tab_id)));
        }

        // Determine desired InstanceKey.
        let target_key = if let Some(ref profile) = req.profile {
            validate_identifier(profile, "profile")?;
            InstanceKey::Profile(profile.clone())
        } else if req.isolated {
            InstanceKey::Isolated(owner.clone())
        } else if self.config.attach_cdp_url.is_some() {
            InstanceKey::Attached
        } else {
            InstanceKey::EphemeralPool
        };

        // Reuse active tab when `new_tab == false` and active tab already matches `target_key`.
        if !req.new_tab
            && let Some(active_id) = self.active_tab_matching(&owner, &target_key)
        {
            let locked = self.lock_tab(&active_id, Some(&owner), cancel).await?;
            if let Some(ref url) = req.url {
                self.navigate(&locked.tab, url, cancel).await?;
            }
            return Ok(self.build_open_response(&owner, Some(&active_id)));
        }

        let instance = self.ensure_instance(&target_key, cancel).await?;
        let _guard = self.lock_instance(&target_key, &instance, cancel).await?;

        if target_key.is_shared_pool() {
            let pool_tabs = self.count_tabs_for_instance(&target_key);
            if pool_tabs >= self.config.limits.max_pool_tabs {
                return Err(BrowserError::LimitExceeded(format!(
                    "shared ephemeral pool reached max_pool_tabs ({})",
                    self.config.limits.max_pool_tabs
                )));
            }
        }

        let created = self
            .backend
            .open_tab(&instance.instance_id, req.url.as_deref(), cancel)
            .await?;
        self.register_tab(&owner, target_key, instance.instance_id, &created, true);
        Ok(self.build_open_response(&owner, Some(&created.tab_id)))
    }

    /// Implements `browser__snapshot`.
    pub async fn snapshot(
        &self,
        actor: &Actor,
        req: SnapshotRequest,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<(SnapshotResponse, Option<Part>)> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let locked = self.lock_tab(&tab_id, Some(&owner), cancel).await?;
        self.snapshot_locked(&locked.tab, &req, blobs, cancel).await
    }

    async fn snapshot_locked(
        &self,
        tab: &OwnedTab,
        req: &SnapshotRequest,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<(SnapshotResponse, Option<Part>)> {
        let tab_id = tab.tab_id.as_str();
        let has_refs = matches!(
            req.mode,
            SnapshotMode::Interactive | SnapshotMode::Full | SnapshotMode::Capture
        );
        if has_refs {
            self.set_refs_current(tab_id, false);
        }
        let snap = match self
            .backend
            .snapshot(
                tab_id,
                req.mode,
                req.diff,
                req.selector.as_deref(),
                req.full_page,
                req.quality,
                cancel,
            )
            .await
        {
            // A dialog can prevent page inspection immediately after a redirect.
            // Observe its tab without allowing a later dialog on another page.
            Err(error @ BrowserError::Conflict { .. }) if error.code() == "dialog_blocked" => {
                self.set_refs_current(tab_id, false);
                if let Ok(tabs) = self.backend.list_tabs(&tab.instance_id, cancel).await
                    && let Some(page) = tabs.iter().find(|page| page.tab_id == tab_id)
                {
                    self.update_tab_meta(tab_id, &page.url, &page.title);
                }
                return Err(error);
            }
            other => other?,
        };

        if !snap.url.is_empty() || !snap.title.is_empty() {
            self.update_tab_meta(tab_id, &snap.url, &snap.title);
        }

        let (content, truncated) = match snap.content {
            Some(raw) => {
                let (bounded, was_trunc) = bounded_web_content(
                    &snap.url,
                    &raw,
                    self.config.limits.max_inline_snapshot_bytes,
                );
                (Some(bounded), was_trunc)
            }
            None => (None, false),
        };

        let mut blob_id = None;
        let mut mime = None;
        let mut size_bytes = None;
        let mut attachment = None;

        if let Some((bytes, bin_mime)) = snap.binary {
            let bridge = blobs.ok_or_else(|| {
                BrowserError::Transport(
                    "BlobStore client unavailable for screenshot/PDF upload".to_owned(),
                )
            })?;
            let ext = match bin_mime.as_str() {
                "image/png" => "png",
                "application/pdf" => "pdf",
                _ => "jpg",
            };
            let fname = format!("browser-{tab_id}.{ext}");
            let uploaded = bridge
                .upload_blob(bytes, bin_mime, Some(fname), cancel)
                .await?;
            blob_id = Some(uploaded.blob_id);
            mime = Some(uploaded.mime);
            size_bytes = Some(uploaded.size_bytes);
            attachment = Some(uploaded.part);
        }

        if has_refs && content.as_deref().is_some_and(|body| !body.is_empty()) {
            self.set_refs_current(tab_id, true);
        }
        Ok((
            SnapshotResponse {
                tab_id: tab_id.to_owned(),
                mode: req.mode,
                url: snap.url,
                title: snap.title,
                content,
                truncated,
                blob_id,
                mime,
                size_bytes,
                idpi_warning: snap.idpi_warning,
            },
            attachment,
        ))
    }

    /// Implements `browser__download`.
    pub async fn download(
        &self,
        actor: &Actor,
        req: DownloadRequest,
        blobs: &dyn BlobBridge,
        cancel: &CancelToken,
    ) -> Result<DownloadResponse> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let parsed = self.security.validate_url(&req.url)?;
        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let locked = self.lock_tab(&tab_id, Some(&owner), cancel).await?;
        locked.tab.require_active()?;

        let dl = self
            .backend
            .download(&tab_id, parsed.as_str(), cancel)
            .await?;
        let raw_len = u64::try_from(dl.bytes.len()).unwrap_or(u64::MAX);
        if self.config.limits.max_download_bytes > 0
            && raw_len > self.config.limits.max_download_bytes
        {
            return Err(BrowserError::LimitExceeded(format!(
                "downloaded payload ({raw_len} bytes) exceeds max_download_bytes ({})",
                self.config.limits.max_download_bytes
            )));
        }

        let fallback_name = parsed
            .path_segments()
            .and_then(|mut segs| segs.next_back())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let name = req
            .name
            .or(dl.filename)
            .or(fallback_name)
            .unwrap_or_else(|| "download.bin".to_owned());
        let mime = resolve_download_mime(&dl.bytes, dl.content_type.as_deref(), Some(&name));
        let uploaded = blobs
            .upload_blob(dl.bytes, mime, Some(name.clone()), cancel)
            .await?;

        Ok(DownloadResponse {
            blob_id: uploaded.blob_id,
            name,
            mime: uploaded.mime,
            size_bytes: uploaded.size_bytes,
            url: parsed.into(),
        })
    }

    /// Implements `browser__handoff`.
    pub async fn handoff(
        &self,
        actor: &Actor,
        req: HandoffRequest,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<(HandoffResponse, Option<Part>)> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let locked = self.lock_tab(&tab_id, Some(&owner), cancel).await?;

        let status = match req.action {
            HandoffAction::Pause => {
                let reason = req
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("manual_handoff");
                self.backend.handoff_pause(&tab_id, reason, cancel).await?
            }
            HandoffAction::Status => {
                let remote = self.backend.handoff_status(&tab_id, cancel).await?;
                // Observing a temporary backend resume must not release the operator's local pause.
                if locked.tab.status.is_paused() && !remote.is_paused() {
                    locked.tab.status.clone()
                } else {
                    remote
                }
            }
            HandoffAction::Resume => self.backend.handoff_resume(&tab_id, cancel).await?,
        };
        self.update_tab_status(&tab_id, status.clone());

        let mut screenshot_blob_id = None;
        let mut attachment = None;
        let want_screenshot = req.action == HandoffAction::Pause && req.screenshot.unwrap_or(true);
        if want_screenshot
            && let Some(bridge) = blobs
            && let Ok(snap) = self
                .backend
                .snapshot(
                    &tab_id,
                    SnapshotMode::Screenshot,
                    false,
                    None,
                    false,
                    Some(70),
                    cancel,
                )
                .await
            && let Some((bytes, mime)) = snap.binary
            && let Ok(up) = bridge
                .upload_blob(bytes, mime, Some(format!("handoff-{tab_id}.jpg")), cancel)
                .await
        {
            screenshot_blob_id = Some(up.blob_id);
            attachment = Some(up.part);
        }

        let current_url = self
            .read_table()
            .tabs
            .get(&tab_id)
            .map_or_default(|t| t.url.clone());

        Ok((
            HandoffResponse {
                tab_id,
                status,
                url: current_url,
                message: req.message,
                screenshot_blob_id,
            },
            attachment,
        ))
    }

    // ── Control Plane (`browser.*`) Operations ───────────────────────────────────────────────

    /// Implements Control Plane `browser.status`.
    pub async fn status(&self, cancel: &CancelToken) -> Result<BrowserStatusReport> {
        let health = self.backend.health(cancel).await;
        let (backend_healthy, backend_version) = match health {
            Ok(h) => (h.healthy, h.version),
            Err(_) => (false, None),
        };
        let profiles = self.list_profiles(cancel).await.unwrap_or_default();
        let table = self.read_table();
        let ephemeral_pool_running = table.instances.contains_key(&InstanceKey::EphemeralPool);
        let isolated_instances_running = table
            .instances
            .keys()
            .filter(|k| matches!(k, InstanceKey::Isolated(_)))
            .count();
        let profile_instances_running = table
            .instances
            .keys()
            .filter(|k| matches!(k, InstanceKey::Profile(_)))
            .count();
        let open_tabs = table.tabs.len();
        let paused_handoff_tabs = table.tabs.values().filter(|t| t.status.is_paused()).count();
        drop(table);

        Ok(BrowserStatusReport {
            group: self.config.group.clone(),
            backend: self.backend.kind().to_owned(),
            backend_healthy,
            backend_version,
            allow_eval: self.config.allow_eval,
            allow_screencast: self.config.allow_screencast,
            stealth_level: self.config.stealth_level,
            ephemeral_pool_running,
            isolated_instances_running,
            profile_instances_running,
            open_tabs,
            paused_handoff_tabs,
            credentials_count: self.vault.count(),
            profiles,
        })
    }

    /// Implements Control Plane `browser.profile.list`.
    pub async fn list_profiles(&self, cancel: &CancelToken) -> Result<Vec<BrowserProfileSummary>> {
        let backend_profiles = self.backend.list_profiles(cancel).await.unwrap_or_default();
        let mut by_name: BTreeMap<String, Option<String>> = BTreeMap::new();
        for name in self.known_profile_names() {
            by_name.insert(name, None);
        }
        for bp in backend_profiles {
            if validate_identifier(&bp.name, "profile").is_ok() {
                by_name.insert(bp.name, Some(bp.id));
            }
        }
        let table = self.read_table();
        let mut out = Vec::with_capacity(by_name.len());
        for (name, backend_id) in by_name {
            let key = InstanceKey::Profile(name.clone());
            let running = table.instances.contains_key(&key);
            let open_tabs = table
                .tabs
                .values()
                .filter(|t| t.instance_key == key)
                .count();
            out.push(BrowserProfileSummary {
                name,
                backend_id,
                running,
                open_tabs,
            });
        }
        Ok(out)
    }

    /// Implements Control Plane `browser.profile.create`.
    pub async fn create_profile(
        &self,
        name: &str,
        cancel: &CancelToken,
    ) -> Result<BrowserProfileSummary> {
        validate_identifier(name, "profile")?;
        let created = self.backend.create_profile(name, cancel).await?;
        self.write_table().known_profiles.insert(name.to_owned());
        Ok(BrowserProfileSummary {
            name: created.name,
            backend_id: Some(created.id),
            running: false,
            open_tabs: 0,
        })
    }

    /// Implements Control Plane `browser.profile.delete`.
    pub async fn delete_profile(&self, name: &str, cancel: &CancelToken) -> Result<()> {
        validate_identifier(name, "profile")?;
        let _start = self.instance_start_lock.lock().await;
        let key = InstanceKey::Profile(name.to_owned());
        let running = {
            let mut table = self.write_table();
            if let Some(entry) = table.instances.get(&key)
                && entry.last_used.try_lock().is_err()
            {
                return Err(BrowserError::Conflict {
                    code: "profile_busy".to_owned(),
                    message: "This profile has an operation in progress. Wait for it to finish."
                        .to_owned(),
                });
            }
            table.remove_instance(&key)
        };
        if let Some(entry) = running {
            self.backend
                .stop_instance(&entry.instance_id, cancel)
                .await?;
        }
        self.backend.delete_profile(name, cancel).await?;
        self.write_table().known_profiles.remove(name);
        Ok(())
    }

    /// Implements Control Plane `browser.tab.list`.
    #[must_use]
    pub fn list_tabs(&self, req: &BrowserTabListRequest) -> BrowserTabListReport {
        let table = self.read_table();
        let mut tabs = Vec::new();
        for tab in table.tabs.values() {
            if let Some(ref want_owner) = req.owner
                && tab.owner != *want_owner
            {
                continue;
            }
            if let Some(ref want_profile) = req.profile
                && tab.instance_key.profile_name() != Some(want_profile.as_str())
            {
                continue;
            }
            let active = table
                .actors
                .get(&tab.owner)
                .and_then(|a| a.active_tab.as_deref())
                == Some(tab.tab_id.as_str());
            tabs.push(tab_to_summary(tab, active));
        }
        BrowserTabListReport { tabs }
    }

    fn control_namespace_label(&self) -> &str {
        self.config
            .control_namespace
            .as_deref()
            .unwrap_or(DEFAULT_BROWSER_CONTROL_NAMESPACE)
    }

    /// Implements Control Plane `<namespace>.tab.close`.
    pub async fn close_tabs(
        &self,
        req: &BrowserTabCloseRequest,
        cancel: &CancelToken,
    ) -> Result<BrowserTabCloseReport> {
        if !req.all && req.tab_id.is_none() && req.owner.is_none() {
            return Err(BrowserError::InvalidArgument(format!(
                "{}.tab.close requires 'tab_id', 'owner', or 'all: true'",
                self.control_namespace_label()
            )));
        }
        let target_ids: Vec<String> = {
            let table = self.read_table();
            if req.all {
                table.tabs.keys().cloned().collect()
            } else if let Some(ref owner) = req.owner {
                table
                    .actors
                    .get(owner)
                    .map_or_default(|a| a.tab_order.clone())
            } else if let Some(ref tid) = req.tab_id {
                if table.tabs.contains_key(tid) {
                    vec![tid.clone()]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        };

        let mut closed = Vec::new();
        for tid in target_ids {
            if self.close_single_tab(&tid, None, cancel).await.is_ok() {
                closed.push(tid);
            }
        }
        Ok(BrowserTabCloseReport { closed })
    }

    /// Implements Control Plane `browser.handoff.pause` and `browser.handoff.resume`.
    pub async fn operator_handoff(
        &self,
        req: &BrowserHandoffControlRequest,
        pause: bool,
        cancel: &CancelToken,
    ) -> Result<TabStatus> {
        let _locked = self.lock_tab(&req.tab_id, None, cancel).await?;
        let status = if pause {
            let reason = req.reason.as_deref().unwrap_or("operator_takeover");
            self.backend
                .handoff_pause(&req.tab_id, reason, cancel)
                .await?
        } else {
            self.backend.handoff_resume(&req.tab_id, cancel).await?
        };
        self.update_tab_status(&req.tab_id, status.clone());
        Ok(status)
    }

    /// Implements Control Plane `browser.state.list`.
    pub async fn state_list(&self, cancel: &CancelToken) -> Result<BrowserStateListReport> {
        let states = self.backend.state_list(cancel).await?;
        Ok(BrowserStateListReport { states })
    }

    /// Implements Control Plane `browser.state.save`.
    pub async fn state_save(&self, req: &BrowserStateRequest, cancel: &CancelToken) -> Result<()> {
        validate_identifier(&req.name, "state")?;
        let _locked = self.lock_tab(&req.tab_id, None, cancel).await?;
        self.backend
            .state_save(&req.tab_id, &req.name, cancel)
            .await
    }

    /// Implements Control Plane `browser.state.load`.
    pub async fn state_load(&self, req: &BrowserStateRequest, cancel: &CancelToken) -> Result<()> {
        validate_identifier(&req.name, "state")?;
        let _locked = self.lock_tab(&req.tab_id, None, cancel).await?;
        self.set_refs_current(&req.tab_id, false);
        self.backend
            .state_load(&req.tab_id, &req.name, cancel)
            .await
    }

    /// Implements Control Plane `browser.state.delete`.
    pub async fn state_delete(
        &self,
        req: &BrowserStateDeleteRequest,
        cancel: &CancelToken,
    ) -> Result<()> {
        validate_identifier(&req.name, "state")?;
        self.backend.state_delete(&req.name, cancel).await
    }

    /// Implements Control Plane `browser.credential.list`.
    #[must_use]
    pub fn credential_list(&self) -> CredentialListReport {
        CredentialListReport {
            credentials: self.vault.list_summaries(),
        }
    }

    /// Implements Control Plane `browser.credential.set`.
    pub fn credential_set(&self, req: CredentialSetRequest) -> Result<CredentialSummary> {
        self.vault.upsert(req)
    }

    /// Implements Control Plane `browser.credential.delete`.
    pub fn credential_delete(&self, req: &CredentialDeleteRequest) -> Result<bool> {
        self.vault.delete(&req.id)
    }

    /// Gracefully shuts down the backend server and clears local state.
    pub async fn shutdown(&self) {
        self.backend.shutdown().await;
        let mut table = self.write_table();
        table.instances.clear();
        table.tabs.clear();
        table.actors.clear();
    }

    // ── Internal Helpers ─────────────────────────────────────────────────────────────────────

    fn resolve_owned_tab_id(&self, owner: &str, explicit: Option<&str>) -> Result<String> {
        let table = self.read_table();
        if let Some(tid) = explicit {
            let tab = table
                .tabs
                .get(tid)
                .ok_or_else(|| BrowserError::NotFound(format!("unknown tab '{tid}'")))?;
            if tab.owner != owner {
                return Err(BrowserError::Unauthorized(
                    "This tab belongs to another actor.".to_owned(),
                ));
            }
            return Ok(tid.to_owned());
        }
        table
            .actors
            .get(owner)
            .and_then(|a| a.active_tab.clone())
            .ok_or_else(|| {
                BrowserError::NotFound(
                    "no active browser tab for this actor; open a tab first".to_owned(),
                )
            })
    }

    async fn navigate(&self, tab: &OwnedTab, url: &str, cancel: &CancelToken) -> Result<()> {
        tab.require_active()?;
        self.set_refs_current(&tab.tab_id, false);
        let updated = self.backend.navigate(&tab.tab_id, url, cancel).await?;
        self.update_tab_meta(&tab.tab_id, &updated.url, &updated.title);
        Ok(())
    }

    fn active_tab_matching(&self, owner: &str, key: &InstanceKey) -> Option<String> {
        let table = self.read_table();
        let active_id = table.actors.get(owner)?.active_tab.as_deref()?;
        let tab = table.tabs.get(active_id)?;
        (tab.instance_key == *key).then(|| active_id.to_owned())
    }

    fn is_tab_tracked(&self, tab_id: &str) -> bool {
        self.read_table().tabs.contains_key(tab_id)
    }

    fn count_tabs_for_instance(&self, key: &InstanceKey) -> usize {
        self.read_table()
            .tabs
            .values()
            .filter(|t| t.instance_key == *key)
            .count()
    }

    fn register_tab(
        &self,
        owner: &str,
        instance_key: InstanceKey,
        instance_id: String,
        bt: &BackendTab,
        make_active: bool,
    ) {
        let mut table = self.write_table();
        table.tabs.insert(
            bt.tab_id.clone(),
            OwnedTab {
                tab_id: bt.tab_id.clone(),
                owner: owner.to_owned(),
                instance_key,
                instance_id,
                status: TabStatus::Active,
                refs_current: false,
                url: bt.url.clone(),
                title: bt.title.clone(),
            },
        );
        let entry = table.actors.entry(owner.to_owned()).or_default();
        if !entry.tab_order.contains(&bt.tab_id) {
            entry.tab_order.push(bt.tab_id.clone());
        }
        if make_active || entry.active_tab.is_none() {
            entry.active_tab = Some(bt.tab_id.clone());
        }
    }

    fn set_active_tab(&self, owner: &str, tab_id: &str) {
        let mut table = self.write_table();
        if let Some(entry) = table.actors.get_mut(owner) {
            entry.active_tab = Some(tab_id.to_owned());
        }
    }

    fn update_tab_meta(&self, tab_id: &str, url: &str, title: &str) {
        let mut table = self.write_table();
        if let Some(tab) = table.tabs.get_mut(tab_id) {
            if !url.is_empty() && url != tab.url {
                tab.refs_current = false;
                url.clone_into(&mut tab.url);
            }
            if !title.is_empty() {
                title.clone_into(&mut tab.title);
            }
        }
    }

    fn set_refs_current(&self, tab_id: &str, current: bool) {
        if let Some(tab) = self.write_table().tabs.get_mut(tab_id) {
            tab.refs_current = current;
        }
    }

    fn update_tab_status(&self, tab_id: &str, status: TabStatus) {
        let mut table = self.write_table();
        if let Some(tab) = table.tabs.get_mut(tab_id) {
            if tab.status.is_paused() && !status.is_paused() {
                tab.refs_current = false;
            }
            tab.status = status;
        }
    }

    fn caller_tab_summaries(&self, owner: &str) -> Vec<TabSummary> {
        let table = self.read_table();
        let Some(actor_tabs) = table.actors.get(owner) else {
            return Vec::new();
        };
        actor_tabs
            .tab_order
            .iter()
            .filter_map(|tid| table.tabs.get(tid))
            .map(|tab| {
                let active = actor_tabs.active_tab.as_deref() == Some(tab.tab_id.as_str());
                tab_to_summary(tab, active)
            })
            .collect()
    }

    fn build_open_response(&self, owner: &str, focus_tab: Option<&str>) -> OpenResponse {
        let tabs = self.caller_tab_summaries(owner);
        let chosen = focus_tab
            .and_then(|id| tabs.iter().find(|t| t.tab_id == id))
            .or_else(|| tabs.iter().find(|t| t.active))
            .or_else(|| tabs.first());
        match chosen {
            Some(tab) => OpenResponse {
                tab_id: Some(tab.tab_id.clone()),
                profile: tab.profile.clone(),
                isolated: tab.isolated,
                url: tab.url.clone(),
                title: tab.title.clone(),
                handoff_paused: tab.status.is_paused(),
                tabs,
            },
            None => OpenResponse {
                tab_id: None,
                profile: None,
                isolated: false,
                url: String::new(),
                title: String::new(),
                handoff_paused: false,
                tabs,
            },
        }
    }

    fn read_table(&self) -> std::sync::RwLockReadGuard<'_, SessionTable> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_table(&self) -> std::sync::RwLockWriteGuard<'_, SessionTable> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl OwnedTab {
    fn require_active(&self) -> Result<()> {
        if self.status.is_paused() {
            return Err(BrowserError::Conflict {
                code: "tab_paused_handoff".to_owned(),
                message: "This tab is paused for human input. Wait for handoff to resume."
                    .to_owned(),
            });
        }
        Ok(())
    }
}

fn remove_tab_from_table(table: &mut SessionTable, tab_id: &str) -> Option<OwnedTab> {
    let owned = table.tabs.remove(tab_id)?;
    if let Some(actor_tabs) = table.actors.get_mut(&owned.owner) {
        actor_tabs.tab_order.retain(|id| id != tab_id);
        if actor_tabs.active_tab.as_deref() == Some(tab_id) {
            actor_tabs.active_tab = actor_tabs.tab_order.last().cloned();
        }
        if actor_tabs.tab_order.is_empty() {
            table.actors.remove(&owned.owner);
        }
    }
    Some(owned)
}

fn tab_to_summary(tab: &OwnedTab, active: bool) -> TabSummary {
    TabSummary {
        tab_id: tab.tab_id.clone(),
        owner: tab.owner.clone(),
        profile: tab.instance_key.profile_name().map(str::to_owned),
        isolated: tab.instance_key.is_isolated(),
        active,
        status: tab.status.clone(),
        title: tab.title.clone(),
        url: tab.url.clone(),
    }
}

const BROWSER_TABS_TRUNCATED_CLOSE: &str = "\n...</browser_tabs>";

/// Sanitizes untrusted inline webpage metadata (`title`, `url`, `reason`, IDPI notice fields)
/// before rendering inside `<browser_tabs>` or plain-text `snapshot` headers so embedded newlines,
/// control characters, quotes, or XML tags cannot break out of runtime envelopes.
pub(crate) fn sanitize_inline_web_metadata(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_control() || ch == '\r' || ch == '\n' || ch == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        prev_space = ch == ' ';
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn clamp_browser_tabs_xml(mut text: String, header_len: usize, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let keep = max_bytes.saturating_sub(BROWSER_TABS_TRUNCATED_CLOSE.len());
    let mut end = keep.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    if let Some(pos) = text.rfind('\n')
        && pos >= header_len.saturating_sub(1)
    {
        text.truncate(pos);
    }
    text.push_str(BROWSER_TABS_TRUNCATED_CLOSE);
    text
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
