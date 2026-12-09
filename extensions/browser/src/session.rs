// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Multi-Bot session scheduler (`SessionManager`), three-tier instance lifecycle (shared
//! ephemeral pool, isolated ephemeral instances, lazy auto-hibernating persistent profiles),
//! deterministic popup attribution, `fill_secret` macro partitioning, and `BeforeInfer` `Zone 3A`
//! live tab rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proto::event::Part;
use proto::{Actor, Value};
use sdk::CancelToken;
use serde_json::{Map, json};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::backend::{BackendTab, BrowserBackend};
use crate::blob_bridge::{BlobBridge, prepare_upload_source, resolve_download_mime};
use crate::contract::{
    ActRequest, ActResponse, ActStep, ActStepOutcome, BrowserConfig, BrowserError,
    BrowserHandoffControlRequest, BrowserProfileSummary, BrowserStateDeleteRequest,
    BrowserStateListReport, BrowserStateRequest, BrowserStatusReport, BrowserTabCloseReport,
    BrowserTabCloseRequest, BrowserTabInputRequest, BrowserTabListReport, BrowserTabListRequest,
    CredentialDeleteRequest, CredentialListReport, CredentialSetRequest, CredentialSummary,
    DEFAULT_BROWSER_CONTROL_NAMESPACE, DownloadRequest, DownloadResponse, HandoffAction,
    HandoffRequest, HandoffResponse, InspectKind, InspectRequest, InspectResponse, MouseButton,
    OpenRequest, OpenResponse, Result, SnapAfter, SnapshotMode, SnapshotRequest, SnapshotResponse,
    TabStatus, TabSummary,
};
use crate::layout::{BrowserLayout, validate_identifier};
use crate::security::{SecurityPolicy, ensure_untrusted_boundary, truncate_utf8_bytes};
use crate::vault::BrowserCredentialVault;

/// Logical key identifying a managed browser instance slot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InstanceKey {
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
    op_lock: Arc<Mutex<()>>,
    in_flight: usize,
    last_used: Instant,
}

#[derive(Debug, Clone)]
struct OwnedTab {
    tab_id: String,
    owner: String,
    instance_key: InstanceKey,
    instance_id: String,
    status: TabStatus,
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
            self.close_single_tab(&target_id, cancel).await?;
            return Ok(self.build_open_response(&owner, None));
        }

        // Case 1: focus / navigate an existing caller-owned tab.
        if let Some(ref tab_id) = req.tab {
            let tab_rec = self.get_owned_tab(&owner, tab_id)?;
            let _inflight = self.enter_in_flight(&tab_rec.instance_key);
            if let Some(ref url) = req.url {
                let updated = self.backend.navigate(tab_id, url, cancel).await?;
                self.update_tab_meta(tab_id, &updated.url, &updated.title);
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
            let _inflight = self.enter_in_flight(&target_key);
            if let Some(ref url) = req.url {
                let updated = self.backend.navigate(&active_id, url, cancel).await?;
                self.update_tab_meta(&active_id, &updated.url, &updated.title);
            }
            return Ok(self.build_open_response(&owner, Some(&active_id)));
        }

        // Otherwise ensure instance is running and open a new tab under its `op_lock`.
        let (instance_id, op_lock) = self.ensure_instance(&target_key, cancel).await?;
        let _inflight = self.enter_in_flight(&target_key);
        let _op_guard = op_lock.lock().await;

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
            .open_tab(&instance_id, req.url.as_deref(), cancel)
            .await?;
        self.register_tab(&owner, target_key, instance_id, &created, true);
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
        let tab_rec = self.get_owned_tab(&owner, &tab_id)?;
        let _inflight = self.enter_in_flight(&tab_rec.instance_key);

        let snap = self
            .backend
            .snapshot(
                &tab_id,
                req.mode,
                req.diff,
                req.selector.as_deref(),
                req.full_page,
                req.quality,
                cancel,
            )
            .await?;

        if !snap.url.is_empty() || !snap.title.is_empty() {
            self.update_tab_meta(&tab_id, &snap.url, &snap.title);
        }

        let (content, truncated) = match snap.content {
            Some(raw) => {
                let wrapped = ensure_untrusted_boundary(&snap.url, &raw);
                let (bounded, was_trunc) =
                    truncate_utf8_bytes(&wrapped, self.config.limits.max_inline_snapshot_bytes);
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

        Ok((
            SnapshotResponse {
                tab_id,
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

    /// Implements `browser__act` with fail-closed `fill_secret` macro partitioning and popup claiming.
    #[allow(clippy::too_many_lines)]
    pub async fn act(
        &self,
        actor: &Actor,
        req: ActRequest,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<ActResponse> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        if req.steps.is_empty() {
            return Err(BrowserError::InvalidArgument(
                "act requires at least one step in 'steps'".to_owned(),
            ));
        }

        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let tab_rec = self.get_owned_tab(&owner, &tab_id)?;
        let _inflight = self.enter_in_flight(&tab_rec.instance_key);
        let op_lock = self.get_instance_op_lock(&tab_rec.instance_key)?;
        let _op_guard = op_lock.lock().await;

        let before_tabs: BTreeSet<String> = self
            .backend
            .list_tabs(&tab_rec.instance_id, cancel)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.tab_id)
            .collect();

        let mut results = Vec::with_capacity(req.steps.len());
        let mut pending_batch: Vec<(usize, String, Value)> = Vec::new();

        for (index, step) in req.steps.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(BrowserError::Cancelled);
            }
            match step {
                ActStep::FillSecret {
                    r#ref,
                    selector,
                    credential,
                    field,
                } => {
                    self.flush_macro_batch(&tab_id, &mut pending_batch, &mut results, cancel)
                        .await?;
                    self.execute_fill_secret(
                        &tab_rec,
                        r#ref.as_deref(),
                        selector.as_deref(),
                        &credential,
                        field,
                        cancel,
                    )
                    .await?;
                    let field_label = match field {
                        crate::contract::SecretField::Username => "username",
                        crate::contract::SecretField::Password => "password",
                        crate::contract::SecretField::Totp => "totp",
                    };
                    results.push(ActStepOutcome {
                        index,
                        op: "fill_secret".to_owned(),
                        ok: true,
                        detail: Some(format!(
                            "injected {field_label} for credential '{credential}'"
                        )),
                    });
                }
                ActStep::UploadBlob {
                    blob_id,
                    selector,
                    filename,
                    preserve_name,
                } => {
                    self.flush_macro_batch(&tab_id, &mut pending_batch, &mut results, cancel)
                        .await?;
                    let bridge = blobs.ok_or_else(|| {
                        BrowserError::Transport(
                            "BlobStore client unavailable for upload_blob".to_owned(),
                        )
                    })?;
                    let fetched = bridge
                        .fetch_blob(&blob_id, self.config.limits.max_upload_bytes, cancel)
                        .await?;
                    let staged = prepare_upload_source(
                        &self.layout.uploads_dir(),
                        &fetched,
                        filename.as_deref(),
                        preserve_name,
                    )?;
                    self.backend
                        .upload(&tab_id, &selector, staged.source.clone(), cancel)
                        .await?;
                    drop(staged);
                    results.push(ActStepOutcome {
                        index,
                        op: "upload_blob".to_owned(),
                        ok: true,
                        detail: Some(format!("uploaded blob '{blob_id}'")),
                    });
                }
                other => {
                    let (op_name, payload) = encode_standard_step(&other)?;
                    pending_batch.push((index, op_name, payload));
                }
            }
        }
        self.flush_macro_batch(&tab_id, &mut pending_batch, &mut results, cancel)
            .await?;

        // Reconcile tab metadata and claim any popup tabs created during this action.
        let after_tabs = self
            .backend
            .list_tabs(&tab_rec.instance_id, cancel)
            .await
            .unwrap_or_default();
        let mut opened_tab_ids = Vec::new();
        for bt in &after_tabs {
            if bt.tab_id == tab_id {
                self.update_tab_meta(&tab_id, &bt.url, &bt.title);
            } else if !before_tabs.contains(&bt.tab_id) && !self.is_tab_tracked(&bt.tab_id) {
                self.register_tab(
                    &owner,
                    tab_rec.instance_key.clone(),
                    tab_rec.instance_id.clone(),
                    bt,
                    false,
                );
                opened_tab_ids.push(bt.tab_id.clone());
            }
        }

        let snapshot = match req.snap_after {
            SnapAfter::None => None,
            SnapAfter::Diff => {
                let (s, _) = self
                    .snapshot_inner_locked(
                        &tab_id,
                        SnapshotMode::Interactive,
                        true,
                        None,
                        false,
                        None,
                        cancel,
                    )
                    .await?;
                Some(s)
            }
            SnapAfter::Interactive => {
                let (s, _) = self
                    .snapshot_inner_locked(
                        &tab_id,
                        SnapshotMode::Interactive,
                        false,
                        None,
                        false,
                        None,
                        cancel,
                    )
                    .await?;
                Some(s)
            }
        };

        let tabs = self.caller_tab_summaries(&owner);
        Ok(ActResponse {
            tab_id,
            results,
            opened_tab_ids,
            tabs,
            snapshot,
        })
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
        let tab_rec = self.get_owned_tab(&owner, &tab_id)?;
        let _inflight = self.enter_in_flight(&tab_rec.instance_key);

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

    /// Implements `browser__inspect`.
    pub async fn inspect(
        &self,
        actor: &Actor,
        req: InspectRequest,
        cancel: &CancelToken,
    ) -> Result<InspectResponse> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        if req.kind == InspectKind::Eval && !self.config.allow_eval {
            return Err(BrowserError::Forbidden(
                "inspect(kind='eval') is disabled on this browser node".to_owned(),
            ));
        }
        if req.kind == InspectKind::Eval
            && req.expr.as_deref().map(str::trim).is_none_or(str::is_empty)
        {
            return Err(BrowserError::InvalidArgument(
                "inspect(kind='eval') requires a non-empty 'expr'".to_owned(),
            ));
        }

        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let tab_rec = self.get_owned_tab(&owner, &tab_id)?;
        let _inflight = self.enter_in_flight(&tab_rec.instance_key);

        let data = self
            .backend
            .inspect(
                &tab_id,
                req.kind,
                req.expr.as_deref(),
                req.filter.as_deref(),
                cancel,
            )
            .await?;

        Ok(InspectResponse {
            tab_id,
            kind: req.kind,
            data,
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
        let tab_rec = self.get_owned_tab(&owner, &tab_id)?;
        let _inflight = self.enter_in_flight(&tab_rec.instance_key);

        let status = match req.action {
            HandoffAction::Pause => {
                let reason = req
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("manual_handoff");
                let st = self.backend.handoff_pause(&tab_id, reason, cancel).await?;
                self.update_tab_status(&tab_id, st.clone());
                st
            }
            HandoffAction::Status => {
                let st = self.backend.handoff_status(&tab_id, cancel).await?;
                self.update_tab_status(&tab_id, st.clone());
                st
            }
            HandoffAction::Resume => {
                let st = self.backend.handoff_resume(&tab_id, cancel).await?;
                self.update_tab_status(&tab_id, st.clone());
                st
            }
        };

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

    // ── Lifecycle Reaping & Idle Hibernation ─────────────────────────────────────────────────

    /// Reaps every tab (and isolated ephemeral instance) owned by `actor_label` (e.g. on
    /// `Signal::BotStatusChanged { status: BotStatus::Closed }`).
    pub async fn reap_actor(&self, actor_label: &str) -> Vec<String> {
        let cancel = CancelToken::new();
        let tab_ids: Vec<String> = {
            let table = self.read_table();
            table
                .actors
                .get(actor_label)
                .map_or_default(|a| a.tab_order.clone())
        };

        let mut closed = Vec::new();
        for tab_id in tab_ids {
            if self.close_single_tab(&tab_id, &cancel).await.is_ok() {
                closed.push(tab_id);
            }
        }

        // Tear down dedicated isolated ephemeral instance for this actor if present.
        let iso_key = InstanceKey::Isolated(actor_label.to_owned());
        let iso_instance = {
            let mut table = self.write_table();
            table.actors.remove(actor_label);
            table.instances.remove(&iso_key)
        };
        if let Some(entry) = iso_instance {
            let _ = self
                .backend
                .stop_instance(&entry.instance_id, &cancel)
                .await;
            info!(actor = actor_label, instance_id = %entry.instance_id, "stopped isolated browser instance for closed actor");
        }

        closed
    }

    /// Hibernates idle empty ephemeral pool or idle persistent profile instances while strictly
    /// preserving any instance with in-flight calls or any `paused_handoff` tab.
    pub async fn sweep_idle(&self, now: Instant) -> IdleSweepReport {
        let cancel = CancelToken::new();
        let candidates: Vec<(InstanceKey, String)> = {
            let table = self.read_table();
            let mut out = Vec::new();
            for (key, entry) in &table.instances {
                if entry.in_flight > 0 {
                    continue;
                }
                let has_paused = table
                    .tabs
                    .values()
                    .any(|t| t.instance_key == *key && t.status.is_paused());
                if has_paused {
                    continue;
                }
                let idle = now.saturating_duration_since(entry.last_used);
                let should_stop = match key {
                    InstanceKey::EphemeralPool => {
                        let pool_empty = !table.tabs.values().any(|t| t.instance_key == *key);
                        self.config.limits.pool_idle_secs > 0
                            && pool_empty
                            && idle >= Duration::from_secs(self.config.limits.pool_idle_secs)
                    }
                    InstanceKey::Isolated(_) => {
                        self.config.limits.pool_idle_secs > 0
                            && idle >= Duration::from_secs(self.config.limits.pool_idle_secs)
                    }
                    InstanceKey::Profile(_) => {
                        self.config.limits.profile_idle_secs > 0
                            && idle >= Duration::from_secs(self.config.limits.profile_idle_secs)
                    }
                    InstanceKey::Attached => false,
                };
                if should_stop {
                    out.push((key.clone(), entry.instance_id.clone()));
                }
            }
            out
        };

        let mut report = IdleSweepReport::default();
        for (key, instance_id) in candidates {
            // Re-check under write lock before evicting.
            let still_eligible = {
                let mut table = self.write_table();
                let busy = table
                    .instances
                    .get(&key)
                    .is_none_or(|e| e.in_flight > 0 || e.instance_id != instance_id);
                let paused = table
                    .tabs
                    .values()
                    .any(|t| t.instance_key == key && t.status.is_paused());
                if busy || paused {
                    false
                } else {
                    table.instances.remove(&key);
                    let victim_tabs: Vec<String> = table
                        .tabs
                        .values()
                        .filter(|t| t.instance_key == key)
                        .map(|t| t.tab_id.clone())
                        .collect();
                    for tid in victim_tabs {
                        remove_tab_from_table(&mut table, &tid);
                    }
                    true
                }
            };

            if still_eligible {
                let _ = self.backend.stop_instance(&instance_id, &cancel).await;
                let label = format!("{key:?}");
                info!(instance = %label, instance_id = %instance_id, "hibernated idle browser instance");
                report.stopped_instances.push(label);
            }
        }
        report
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
        let key = InstanceKey::Profile(name.to_owned());
        let running = {
            let mut table = self.write_table();
            table.known_profiles.remove(name);
            let victim_tabs: Vec<String> = table
                .tabs
                .values()
                .filter(|t| t.instance_key == key)
                .map(|t| t.tab_id.clone())
                .collect();
            for tid in victim_tabs {
                remove_tab_from_table(&mut table, &tid);
            }
            table.instances.remove(&key)
        };
        if let Some(entry) = running {
            let _ = self.backend.stop_instance(&entry.instance_id, cancel).await;
        }
        self.backend.delete_profile(name, cancel).await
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
            if self.close_single_tab(&tid, cancel).await.is_ok() {
                closed.push(tid);
            }
        }
        Ok(BrowserTabCloseReport { closed })
    }

    /// Implements Control Plane `browser.tab.input` (operator direct mouse/keyboard input).
    pub async fn operator_input(
        &self,
        req: BrowserTabInputRequest,
        cancel: &CancelToken,
    ) -> Result<Vec<ActStepOutcome>> {
        if req.steps.is_empty() {
            return Err(BrowserError::InvalidArgument(format!(
                "{}.tab.input requires at least one step",
                self.control_namespace_label()
            )));
        }
        let (tab_key, paused_reason) = {
            let table = self.read_table();
            let tab = table
                .tabs
                .get(&req.tab_id)
                .ok_or_else(|| BrowserError::NotFound(format!("unknown tab '{}'", req.tab_id)))?;
            let reason = match &tab.status {
                TabStatus::PausedHandoff { reason, .. } => Some(reason.clone()),
                TabStatus::Active => None,
            };
            (tab.instance_key.clone(), reason)
        };
        let _inflight = self.enter_in_flight(&tab_key);
        let op_lock = self.get_instance_op_lock(&tab_key)?;
        let _op_guard = op_lock.lock().await;

        // While holding `op_lock` (preventing any concurrent Bot action), temporarily lift the
        // PinchTab handoff gate so the human operator's input can execute, then immediately
        // re-apply `paused_handoff` before releasing `op_lock`.
        if paused_reason.is_some() {
            let _ = self.backend.handoff_resume(&req.tab_id, cancel).await;
        }

        let exec_result: Result<Vec<ActStepOutcome>> = async {
            let mut results = Vec::with_capacity(req.steps.len());
            for (index, step) in req.steps.into_iter().enumerate() {
                match step {
                    ActStep::FillSecret { .. } | ActStep::UploadBlob { .. } => {
                        return Err(BrowserError::InvalidArgument(format!(
                            "{}.tab.input supports direct input steps only (not fill_secret/upload_blob)",
                            self.control_namespace_label()
                        )));
                    }
                    other => {
                        let (op, payload) = encode_standard_step(&other)?;
                        let res = self.backend.action(&req.tab_id, payload, cancel).await?;
                        results.push(ActStepOutcome {
                            index,
                            op,
                            ok: res.ok,
                            detail: res.detail,
                        });
                    }
                }
            }
            Ok(results)
        }
        .await;

        if let Some(ref reason) = paused_reason
            && let Ok(st) = self
                .backend
                .handoff_pause(&req.tab_id, reason, &CancelToken::new())
                .await
        {
            self.update_tab_status(&req.tab_id, st);
        }

        exec_result
    }

    /// Implements Control Plane `browser.handoff.pause` and `browser.handoff.resume`.
    pub async fn operator_handoff(
        &self,
        req: &BrowserHandoffControlRequest,
        pause: bool,
        cancel: &CancelToken,
    ) -> Result<TabStatus> {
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
        self.backend
            .state_save(&req.tab_id, &req.name, cancel)
            .await
    }

    /// Implements Control Plane `browser.state.load`.
    pub async fn state_load(&self, req: &BrowserStateRequest, cancel: &CancelToken) -> Result<()> {
        validate_identifier(&req.name, "state")?;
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

    async fn execute_fill_secret(
        &self,
        owned: &OwnedTab,
        target_ref: Option<&str>,
        target_selector: Option<&str>,
        credential_id: &str,
        field: crate::contract::SecretField,
        cancel: &CancelToken,
    ) -> Result<()> {
        if owned.instance_key.is_shared_pool() {
            return Err(BrowserError::Forbidden(
                "fill_secret is forbidden in the shared unisolated ephemeral pool; open a named persistent profile or pass isolated: true"
                    .to_owned(),
            ));
        }
        if target_ref.is_none() && target_selector.is_none() {
            return Err(BrowserError::InvalidArgument(
                "fill_secret requires 'ref' or 'selector'".to_owned(),
            ));
        }

        let origin = self.backend.live_origin(&owned.tab_id, cancel).await?;
        let resolved = self
            .vault
            .resolve_fill(credential_id, field, unix_now_secs())?;
        self.security.validate_secret_origin(
            &origin.tab_url,
            origin.frame_url.as_deref(),
            &resolved.domains,
        )?;

        let mut payload = Map::new();
        payload.insert("kind".to_owned(), json!("fill"));
        if let Some(r) = target_ref {
            payload.insert("ref".to_owned(), json!(r));
        }
        if let Some(s) = target_selector {
            payload.insert("selector".to_owned(), json!(s));
        }
        payload.insert("text".to_owned(), json!(&*resolved.value));
        let res = self
            .backend
            .action(&owned.tab_id, Value::Object(payload), cancel)
            .await?;
        drop(resolved);

        if !res.ok {
            return Err(BrowserError::Backend(format!(
                "fill_secret backend fill failed for credential '{credential_id}'"
            )));
        }
        Ok(())
    }

    async fn flush_macro_batch(
        &self,
        tab_id: &str,
        pending: &mut Vec<(usize, String, Value)>,
        results: &mut Vec<ActStepOutcome>,
        cancel: &CancelToken,
    ) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(pending);
        if batch.len() == 1 {
            let (index, op, payload) = batch
                .into_iter()
                .next()
                .ok_or_else(|| BrowserError::Backend("empty single-step batch".to_owned()))?;
            let out = self.backend.action(tab_id, payload, cancel).await?;
            results.push(ActStepOutcome {
                index,
                op,
                ok: out.ok,
                detail: out.detail,
            });
            return Ok(());
        }

        let payloads: Vec<Value> = batch.iter().map(|(_, _, p)| p.clone()).collect();
        let outcomes = self.backend.macro_steps(tab_id, payloads, cancel).await?;
        for (idx, (step_index, op, _)) in batch.into_iter().enumerate() {
            let out = outcomes.get(idx);
            results.push(ActStepOutcome {
                index: step_index,
                op,
                ok: out.is_none_or(|o| o.ok),
                detail: out.and_then(|o| o.detail.clone()),
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn snapshot_inner_locked(
        &self,
        tab_id: &str,
        mode: SnapshotMode,
        diff: bool,
        selector: Option<&str>,
        full_page: bool,
        quality: Option<u8>,
        cancel: &CancelToken,
    ) -> Result<(SnapshotResponse, Option<Part>)> {
        let snap = self
            .backend
            .snapshot(tab_id, mode, diff, selector, full_page, quality, cancel)
            .await?;
        let (content, truncated) = match snap.content {
            Some(raw) => {
                let wrapped = ensure_untrusted_boundary(&snap.url, &raw);
                let (bounded, was_trunc) =
                    truncate_utf8_bytes(&wrapped, self.config.limits.max_inline_snapshot_bytes);
                (Some(bounded), was_trunc)
            }
            None => (None, false),
        };
        Ok((
            SnapshotResponse {
                tab_id: tab_id.to_owned(),
                mode,
                url: snap.url,
                title: snap.title,
                content,
                truncated,
                blob_id: None,
                mime: None,
                size_bytes: None,
                idpi_warning: snap.idpi_warning,
            },
            None,
        ))
    }

    async fn ensure_instance(
        &self,
        key: &InstanceKey,
        cancel: &CancelToken,
    ) -> Result<(String, Arc<Mutex<()>>)> {
        if let Some(entry) = self.read_table().instances.get(key) {
            return Ok((entry.instance_id.clone(), Arc::clone(&entry.op_lock)));
        }

        let _start_guard = self.instance_start_lock.lock().await;
        if let Some(entry) = self.read_table().instances.get(key) {
            return Ok((entry.instance_id.clone(), Arc::clone(&entry.op_lock)));
        }

        if let InstanceKey::Isolated(_) = key {
            let running_iso = self
                .read_table()
                .instances
                .keys()
                .filter(|k| matches!(k, InstanceKey::Isolated(_)))
                .count();
            if running_iso >= self.config.limits.max_ephemeral_instances {
                return Err(BrowserError::LimitExceeded(format!(
                    "maximum concurrent isolated ephemeral browser instances ({}) reached",
                    self.config.limits.max_ephemeral_instances
                )));
            }
        }

        let started = match key {
            InstanceKey::EphemeralPool | InstanceKey::Isolated(_) => {
                self.backend.start_instance(None, cancel).await?
            }
            InstanceKey::Profile(name) => {
                // Ensure profile exists lazily so first-time use never fails unnecessarily.
                if !self.read_table().known_profiles.contains(name) {
                    let _ = self.backend.create_profile(name, cancel).await;
                    self.write_table().known_profiles.insert(name.clone());
                }
                self.backend.start_instance(Some(name), cancel).await?
            }
            InstanceKey::Attached => {
                let cdp_url = self.config.attach_cdp_url.as_deref().ok_or_else(|| {
                    BrowserError::InvalidArgument("attach_cdp_url is not configured".to_owned())
                })?;
                self.backend.attach_cdp(cdp_url, cancel).await?
            }
        };

        let op_lock = Arc::new(Mutex::new(()));
        let entry = InstanceEntry {
            instance_id: started.id.clone(),
            op_lock: Arc::clone(&op_lock),
            in_flight: 0,
            last_used: Instant::now(),
        };
        self.write_table().instances.insert(key.clone(), entry);
        Ok((started.id, op_lock))
    }

    async fn close_single_tab(&self, tab_id: &str, cancel: &CancelToken) -> Result<()> {
        let removed = {
            let mut table = self.write_table();
            remove_tab_from_table(&mut table, tab_id)
        };
        let Some(owned) = removed else {
            return Err(BrowserError::NotFound(format!("unknown tab '{tab_id}'")));
        };
        let _ = self.backend.close_tab(tab_id, cancel).await;

        // If the shared ephemeral pool just became empty, wipe cookies on best effort.
        if owned.instance_key.is_shared_pool() {
            let pool_empty = !self
                .read_table()
                .tabs
                .values()
                .any(|t| t.instance_key.is_shared_pool());
            if pool_empty {
                let _ = self.backend.clear_cookies(tab_id, cancel).await;
            }
        }
        Ok(())
    }

    fn resolve_owned_tab_id(&self, owner: &str, explicit: Option<&str>) -> Result<String> {
        let table = self.read_table();
        if let Some(tid) = explicit {
            let tab = table
                .tabs
                .get(tid)
                .ok_or_else(|| BrowserError::NotFound(format!("unknown tab '{tid}'")))?;
            if tab.owner != owner {
                return Err(BrowserError::Unauthorized(format!(
                    "tab '{tid}' is owned by '{}', not '{owner}'",
                    tab.owner
                )));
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

    fn get_owned_tab(&self, owner: &str, tab_id: &str) -> Result<OwnedTab> {
        let table = self.read_table();
        let tab = table
            .tabs
            .get(tab_id)
            .ok_or_else(|| BrowserError::NotFound(format!("unknown tab '{tab_id}'")))?;
        if tab.owner != owner {
            return Err(BrowserError::Unauthorized(format!(
                "tab '{tab_id}' is owned by '{}', not '{owner}'",
                tab.owner
            )));
        }
        Ok(tab.clone())
    }

    fn active_tab_matching(&self, owner: &str, key: &InstanceKey) -> Option<String> {
        let table = self.read_table();
        let active_id = table.actors.get(owner)?.active_tab.as_deref()?;
        let tab = table.tabs.get(active_id)?;
        (tab.instance_key == *key).then(|| active_id.to_owned())
    }

    fn get_instance_op_lock(&self, key: &InstanceKey) -> Result<Arc<Mutex<()>>> {
        self.read_table()
            .instances
            .get(key)
            .map(|e| Arc::clone(&e.op_lock))
            .ok_or_else(|| {
                let label = match key {
                    InstanceKey::EphemeralPool => "ephemeral pool".to_owned(),
                    InstanceKey::Isolated(actor) => format!("isolated browser ({actor})"),
                    InstanceKey::Profile(name) => format!("profile '{name}'"),
                    InstanceKey::Attached => "attached browser".to_owned(),
                };
                BrowserError::Backend(format!("browser instance {label} is no longer running"))
            })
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
            if !url.is_empty() {
                url.clone_into(&mut tab.url);
            }
            if !title.is_empty() {
                title.clone_into(&mut tab.title);
            }
        }
    }

    fn update_tab_status(&self, tab_id: &str, status: TabStatus) {
        let mut table = self.write_table();
        if let Some(tab) = table.tabs.get_mut(tab_id) {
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

    fn enter_in_flight(&self, key: &InstanceKey) -> InFlightGuard<'_> {
        {
            let mut table = self.write_table();
            if let Some(entry) = table.instances.get_mut(key) {
                entry.in_flight = entry.in_flight.saturating_add(1);
                entry.last_used = Instant::now();
            }
        }
        InFlightGuard {
            manager: self,
            key: key.clone(),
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

struct InFlightGuard<'a> {
    manager: &'a SessionManager,
    key: InstanceKey,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut table = self.manager.write_table();
        if let Some(entry) = table.instances.get_mut(&self.key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
            entry.last_used = Instant::now();
        }
    }
}

fn remove_tab_from_table(table: &mut SessionTable, tab_id: &str) -> Option<OwnedTab> {
    let owned = table.tabs.remove(tab_id)?;
    if let Some(actor_tabs) = table.actors.get_mut(&owned.owner) {
        actor_tabs.tab_order.retain(|id| id != tab_id);
        if actor_tabs.active_tab.as_deref() == Some(tab_id) {
            actor_tabs.active_tab = actor_tabs.tab_order.last().cloned();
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

#[allow(clippy::too_many_lines)]
fn encode_standard_step(step: &ActStep) -> Result<(String, Value)> {
    let mut obj = Map::new();
    let op = match step {
        ActStep::Click { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "click")?;
            obj.insert("kind".to_owned(), json!("click"));
            "click"
        }
        ActStep::Dblclick { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "dblclick")?;
            obj.insert("kind".to_owned(), json!("dblclick"));
            "dblclick"
        }
        ActStep::Hover { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "hover")?;
            obj.insert("kind".to_owned(), json!("hover"));
            "hover"
        }
        ActStep::Focus { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "focus")?;
            obj.insert("kind".to_owned(), json!("focus"));
            "focus"
        }
        ActStep::Fill {
            r#ref,
            selector,
            text,
        } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "fill")?;
            obj.insert("kind".to_owned(), json!("fill"));
            obj.insert("text".to_owned(), json!(text));
            "fill"
        }
        ActStep::Type {
            r#ref,
            selector,
            text,
        } => {
            if let Some(r) = r#ref {
                obj.insert("ref".to_owned(), json!(r));
            }
            if let Some(s) = selector {
                obj.insert("selector".to_owned(), json!(s));
            }
            obj.insert("kind".to_owned(), json!("type"));
            obj.insert("text".to_owned(), json!(text));
            "type"
        }
        ActStep::InsertText {
            r#ref,
            selector,
            text,
        } => {
            if let Some(r) = r#ref {
                obj.insert("ref".to_owned(), json!(r));
            }
            if let Some(s) = selector {
                obj.insert("selector".to_owned(), json!(s));
            }
            obj.insert("kind".to_owned(), json!("keyboard-inserttext"));
            obj.insert("text".to_owned(), json!(text));
            "insert_text"
        }
        ActStep::Press { key, r#ref } => {
            if let Some(r) = r#ref {
                obj.insert("ref".to_owned(), json!(r));
            }
            obj.insert("kind".to_owned(), json!("press"));
            obj.insert("key".to_owned(), json!(key));
            "press"
        }
        ActStep::Select {
            r#ref,
            selector,
            value,
        } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "select")?;
            obj.insert("kind".to_owned(), json!("select"));
            obj.insert("value".to_owned(), json!(value));
            "select"
        }
        ActStep::Check { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "check")?;
            obj.insert("kind".to_owned(), json!("check"));
            "check"
        }
        ActStep::Uncheck { r#ref, selector } => {
            insert_target(&mut obj, r#ref.as_deref(), selector.as_deref(), "uncheck")?;
            obj.insert("kind".to_owned(), json!("uncheck"));
            "uncheck"
        }
        ActStep::Scroll {
            r#ref,
            delta_x,
            delta_y,
        } => {
            if let Some(r) = r#ref {
                obj.insert("ref".to_owned(), json!(r));
            }
            obj.insert("kind".to_owned(), json!("scroll"));
            obj.insert("scrollX".to_owned(), json!(delta_x));
            obj.insert("scrollY".to_owned(), json!(delta_y));
            "scroll"
        }
        ActStep::Wait {
            ms,
            selector,
            text,
            url,
        } => {
            obj.insert("kind".to_owned(), json!("wait"));
            if let Some(ms) = ms {
                obj.insert("ms".to_owned(), json!(ms));
            }
            if let Some(selector) = selector {
                obj.insert("selector".to_owned(), json!(selector));
            }
            if let Some(text) = text {
                obj.insert("text".to_owned(), json!(text));
            }
            if let Some(url) = url {
                obj.insert("url".to_owned(), json!(url));
            }
            "wait"
        }
        ActStep::Back => {
            obj.insert("kind".to_owned(), json!("back"));
            "back"
        }
        ActStep::Forward => {
            obj.insert("kind".to_owned(), json!("forward"));
            "forward"
        }
        ActStep::Dialog {
            accept,
            prompt_text,
        } => {
            obj.insert("kind".to_owned(), json!("dialog"));
            obj.insert("accept".to_owned(), json!(accept));
            if let Some(text) = prompt_text {
                obj.insert("promptText".to_owned(), json!(text));
            }
            "dialog"
        }
        ActStep::Mouse {
            action,
            x,
            y,
            button,
            delta_x,
            delta_y,
        } => {
            let kind = match action.as_str() {
                "move" => "mouse-move",
                "down" => "mouse-down",
                "up" => "mouse-up",
                "wheel" => "mouse-wheel",
                other => {
                    return Err(BrowserError::InvalidArgument(format!(
                        "unsupported mouse action '{other}' (expected move|down|up|wheel)"
                    )));
                }
            };
            obj.insert("kind".to_owned(), json!(kind));
            if let Some(x) = x {
                obj.insert("x".to_owned(), json!(x));
            }
            if let Some(y) = y {
                obj.insert("y".to_owned(), json!(y));
            }
            let btn = match button {
                MouseButton::Left => "left",
                MouseButton::Right => "right",
                MouseButton::Middle => "middle",
            };
            obj.insert("button".to_owned(), json!(btn));
            if let Some(dx) = delta_x {
                obj.insert("deltaX".to_owned(), json!(dx));
            }
            if let Some(dy) = delta_y {
                obj.insert("deltaY".to_owned(), json!(dy));
            }
            "mouse"
        }
        ActStep::FillSecret { .. } | ActStep::UploadBlob { .. } => {
            return Err(BrowserError::InvalidArgument(
                "fill_secret/upload_blob must be partitioned before macro encoding".to_owned(),
            ));
        }
    };
    Ok((op.to_owned(), Value::Object(obj)))
}

fn insert_target(
    obj: &mut Map<String, Value>,
    r#ref: Option<&str>,
    selector: Option<&str>,
    op: &str,
) -> Result<()> {
    if r#ref.is_none() && selector.is_none() {
        return Err(BrowserError::InvalidArgument(format!(
            "act step '{op}' requires 'ref' or 'selector'"
        )));
    }
    if let Some(r) = r#ref {
        obj.insert("ref".to_owned(), json!(r));
    }
    if let Some(s) = selector {
        obj.insert("selector".to_owned(), json!(s));
    }
    Ok(())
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
