// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Supervised `PinchTab` HTTP/CDP backend (`PinchTabBackend`) implementing [`BrowserBackend`].
//!
//! Spawns a single loopback `pinchtab server` inside a managed process group (`process-wrap 11`
//! `ProcessGroup::leader()` / `JobObject` + `KillOnDrop`), authenticates every call with a
//! per-boot CSPRNG 256-bit bearer token, reconciles crashes via exponential backoff, and seals
//! exported browser session states (`browser.state.*`) using `XChaCha20-Poly1305` derived from
//! [`BrowserMasterKey`].

mod actions;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
#[cfg(windows)]
use process_wrap::tokio::JobObject;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use proto::{Map, Value};
use rand::Rng as _;
use reqwest::header::{AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Client, Method, Response, StatusCode};
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::backend::{
    ActionEffect, BackendDownload, BackendHealth, BackendInstance, BackendProfile, BackendSnapshot,
    BackendTab, BackendUploadSource, BrowserBackend,
};
use crate::contract::{
    ActStep, BrowserConfig, BrowserError, BrowserStateSummary, IdpiNotice, InspectKind, Result,
    SnapshotMode, TabStatus,
};
use crate::layout::{BrowserLayout, ensure_dir_0700, validate_identifier};
use crate::vault::{BrowserMasterKey, read_secret_file_checked, write_file_atomic_0600};
use actions::{element_action, unconfirmed_action};

const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(120);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const INSTANCE_READY_TIMEOUT: Duration = Duration::from_secs(30);
const INSTANCE_POLL_INTERVAL: Duration = Duration::from_millis(150);
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_STATE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(4);
const INSTANCE_PORT_SPAN: u16 = 32;

/// Callback invoked whenever the supervised `pinchtab server` crashes and restarts so
/// [`crate::session::SessionManager`] can clear stale instance/tab state.
pub(crate) type RestartCallback = Arc<dyn Fn() + Send + Sync>;

/// Supervised `PinchTab` process handle + authenticated HTTP client.
pub(crate) struct PinchTabBackend {
    config: BrowserConfig,
    layout: BrowserLayout,
    master_key: BrowserMasterKey,
    binary: PathBuf,
    base_url: String,
    port: u16,
    instance_port_start: u16,
    bearer_token: Zeroizing<String>,
    http: Client,
    child: Mutex<Option<Box<dyn ChildWrapper>>>,
    /// Maps `PinchTab` instance ID -> profile folder name under `<profiles>/` for staged uploads.
    instance_profiles: RwLock<BTreeMap<String, String>>,
    /// Maps `PinchTab` tab ID -> `PinchTab` instance ID for staged upload resolution.
    tab_instances: RwLock<BTreeMap<String, String>>,
    shutting_down: AtomicBool,
    restart_callback: RwLock<Option<RestartCallback>>,
    watcher_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for PinchTabBackend {
    fn drop(&mut self) {
        if let Some(task) = self.watcher_handle.get_mut().take() {
            task.abort();
        }
        // An early return can bypass shutdown(). PinchTab's instances run in separate
        // process groups. Give its SIGTERM handler time to stop them before KillOnDrop.
        #[cfg(unix)]
        if let Some(mut child) = self.child.get_mut().take()
            && child.signal(libc::SIGTERM).is_ok()
        {
            let mut reap = move || {
                let deadline = std::time::Instant::now() + SHUTDOWN_GRACE;
                while std::time::Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(25));
                }
            };
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(reap);
            } else {
                reap();
            }
        }
    }
}

impl fmt::Debug for PinchTabBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinchTabBackend")
            .field("binary", &self.binary)
            .field("base_url", &self.base_url)
            .field("port", &self.port)
            .field("bearer_token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl PinchTabBackend {
    /// Spawns and verifies a supervised loopback `pinchtab server` instance.
    pub(crate) async fn start(
        config: BrowserConfig,
        layout: BrowserLayout,
        master_key: BrowserMasterKey,
    ) -> Result<Arc<Self>> {
        let binary = resolve_pinchtab_binary(&config.pinchtab_bin)?;
        let port = pick_free_loopback_port()?;
        let instance_port_start = pick_free_port_range(INSTANCE_PORT_SPAN)?;
        let bearer_token = generate_bearer_token();

        let mut default_headers = HeaderMap::new();
        let mut auth_val = HeaderValue::from_str(&format!("Bearer {}", *bearer_token))
            .map_err(|err| BrowserError::Backend(format!("invalid bearer token header: {err}")))?;
        auth_val.set_sensitive(true);
        default_headers.insert(AUTHORIZATION, auth_val);

        let http = Client::builder()
            .default_headers(default_headers)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(HTTP_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|err| BrowserError::Transport(format!("build reqwest client: {err}")))?;

        let backend = Arc::new(Self {
            config,
            layout,
            master_key,
            binary,
            base_url: format!("http://127.0.0.1:{port}"),
            port,
            instance_port_start,
            bearer_token,
            http,
            child: Mutex::new(None),
            instance_profiles: RwLock::new(BTreeMap::new()),
            tab_instances: RwLock::new(BTreeMap::new()),
            shutting_down: AtomicBool::new(false),
            restart_callback: RwLock::new(None),
            watcher_handle: Mutex::new(None),
        });

        backend.write_pinchtab_config()?;
        backend.spawn_and_wait_healthy().await?;
        backend.spawn_supervisor_task();

        info!(
            port = backend.port,
            binary = %backend.binary.display(),
            "supervised pinchtab server started"
        );
        Ok(backend)
    }

    /// Registers a callback fired whenever the supervised `pinchtab server` restarts after a crash.
    pub(crate) async fn set_restart_callback(&self, cb: RestartCallback) {
        *self.restart_callback.write().await = Some(cb);
    }

    fn write_pinchtab_config(&self) -> Result<()> {
        let trusted_cidrs = collect_trusted_cidrs(&self.config.allow_internal_hosts);
        let extra_flags = build_chromium_extra_flags(&self.config);
        let stealth_level = self.config.stealth_level.as_str();
        let browser_bin = self
            .config
            .chrome_bin
            .as_ref()
            .map_or_default(|p| p.display().to_string());

        let cfg = json!({
            "server": {
                "bind": "127.0.0.1",
                "port": self.port.to_string(),
                "token": &*self.bearer_token,
                "stateDir": self.layout.pinchtab_dir().display().to_string(),
            },
            "browser": {
                "binary": browser_bin,
                "extraFlags": extra_flags,
            },
            "profiles": {
                "baseDir": self.layout.profiles_dir().display().to_string(),
            },
            "multiInstance": {
                "strategy": "explicit",
                "allocationPolicy": "fcfs",
                "instancePortStart": self.instance_port_start,
                "instancePortEnd": self.instance_port_start.saturating_add(INSTANCE_PORT_SPAN),
            },
            "instanceDefaults": {
                "mode": "headless",
                "stealthLevel": stealth_level,
                "maxTabs": self.config.limits.max_pool_tabs,
            },
            "security": {
                "allowEvaluate": self.config.allow_eval,
                "allowMacro": false,
                "allowScreencast": self.config.allow_screencast,
                "allowDownload": true,
                "allowUpload": true,
                "allowCookies": true,
                "allowStateExport": true,
                "allowFileScheme": false,
                "enableActionGuards": true,
                "downloadMaxBytes": self.config.limits.max_download_bytes,
                "uploadMaxFileBytes": self.config.limits.max_upload_bytes,
                "uploadMaxTotalBytes": self.config.limits.max_upload_bytes.saturating_mul(2),
                "uploadMaxRequestBytes": self.config.limits.max_upload_bytes.saturating_mul(2),
                "trustedResolveCIDRs": trusted_cidrs,
                "idpi": {
                    "enabled": true,
                    "strictMode": false,
                    "scanContent": true,
                    // The session adds a single bounded envelope after extracting the page.
                    "wrapContent": false,
                },
            },
        });

        let payload = Zeroizing::new(serde_json::to_vec_pretty(&cfg).map_err(|err| {
            BrowserError::Backend(format!("serialize pinchtab config.json failed: {err}"))
        })?);
        write_file_atomic_0600(&self.layout.pinchtab_config_path(), &payload)?;
        Ok(())
    }

    fn spawn_child(&self) -> Result<Box<dyn ChildWrapper>> {
        let state_key = self.master_key.derive_pinchtab_state_key()?;
        let mut cmd = Command::new(&self.binary);
        cmd.arg("server")
            .env("PINCHTAB_CONFIG", self.layout.pinchtab_config_path())
            .env("PINCHTAB_STATE_KEY", &*state_key)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrapped.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(JobObject);
        wrapped.wrap(KillOnDrop);

        wrapped.spawn().map_err(|err| {
            BrowserError::Backend(format!(
                "failed to spawn pinchtab binary '{}': {err}",
                self.binary.display()
            ))
        })
    }

    async fn kill_and_clear_child(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = Box::into_pin(child.kill()).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
    }

    async fn spawn_and_wait_healthy(&self) -> Result<()> {
        let spawned = self.spawn_child()?;
        {
            let mut slot = self.child.lock().await;
            *slot = Some(spawned);
        }

        let startup_timeout = self.config.startup_timeout.unwrap_or(STARTUP_TIMEOUT);
        let deadline = Instant::now() + startup_timeout;
        while Instant::now() < deadline {
            if self.shutting_down.load(Ordering::SeqCst) {
                self.kill_and_clear_child().await;
                return Err(BrowserError::Cancelled);
            }
            let probe_timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2));
            if !probe_timeout.is_zero()
                && let Ok(resp) = self
                    .http
                    .get(format!("{}/health", self.base_url))
                    .timeout(probe_timeout)
                    .send()
                    .await
                && resp.status().is_success()
            {
                return Ok(());
            }
            // Check whether child died immediately on startup.
            let exited = {
                let mut slot = self.child.lock().await;
                let status = slot.as_mut().and_then(|c| c.try_wait().ok().flatten());
                if status.is_some() {
                    *slot = None;
                }
                status
            };
            if let Some(status) = exited {
                return Err(BrowserError::Backend(format!(
                    "pinchtab server exited prematurely during startup ({status})"
                )));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::sleep(HEALTH_POLL_INTERVAL.min(remaining)).await;
        }

        self.kill_and_clear_child().await;
        Err(BrowserError::Backend(format!(
            "pinchtab server did not become healthy within {startup_timeout:?} on 127.0.0.1:{}",
            self.port
        )))
    }

    fn spawn_supervisor_task(self: &Arc<Self>) {
        let backend = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            let mut backoff_ms = 500_u64;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(this) = backend.upgrade() else {
                    break;
                };
                if this.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                let restart_trigger = {
                    let mut slot = this.child.lock().await;
                    match slot.as_mut() {
                        Some(child) => match child.try_wait().ok().flatten() {
                            Some(status) => {
                                *slot = None;
                                Some((true, status.to_string()))
                            }
                            None => None,
                        },
                        None => Some((false, "previous restart failed".to_owned())),
                    }
                };
                if let Some((was_running, reason)) = restart_trigger {
                    if this.shutting_down.load(Ordering::SeqCst) {
                        break;
                    }
                    warn!(%reason, backoff_ms, "pinchtab server not running; restarting");
                    if was_running {
                        this.instance_profiles.write().await.clear();
                        this.tab_instances.write().await.clear();
                        if let Some(cb) = this.restart_callback.read().await.clone() {
                            cb();
                        }
                    }

                    let mut jitter_buf = [0_u8; 1];
                    rand::rng().fill_bytes(&mut jitter_buf);
                    let jitter = u64::from(jitter_buf[0]);
                    drop(this);
                    tokio::time::sleep(Duration::from_millis(backoff_ms.saturating_add(jitter)))
                        .await;
                    let Some(this) = backend.upgrade() else {
                        break;
                    };
                    if this.shutting_down.load(Ordering::SeqCst) {
                        break;
                    }
                    match this.spawn_and_wait_healthy().await {
                        Ok(()) => {
                            info!("pinchtab server restarted cleanly");
                            backoff_ms = 500;
                        }
                        Err(err) => {
                            warn!(error = %err, "pinchtab restart attempt failed");
                            backoff_ms = (backoff_ms.saturating_mul(2)).min(15_000);
                        }
                    }
                }
            }
        });
        if let Ok(mut guard) = self.watcher_handle.try_lock() {
            *guard = Some(handle);
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        cancel: &CancelToken,
    ) -> Result<Response> {
        if cancel.is_cancelled() {
            return Err(BrowserError::Cancelled);
        }
        let url = format!("{}{path}", self.base_url);
        let mut req = self.http.request(method, &url);
        if let Some(json_body) = body {
            req = req.json(&json_body);
        }
        let resp = tokio::select! {
            () = cancel.cancelled() => return Err(BrowserError::Cancelled),
            res = req.send() => res.map_err(|_| {
                BrowserError::Transport("The browser did not respond.".to_owned())
            })?,
        };
        if resp.status().is_success() {
            return Ok(resp);
        }
        Err(map_pinchtab_error(resp).await)
    }

    async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        cancel: &CancelToken,
    ) -> Result<Value> {
        let resp = self.request(method, path, body, cancel).await?;
        let text = tokio::select! {
            () = cancel.cancelled() => return Err(BrowserError::Cancelled),
            body = resp.text() => body.map_err(|_| BrowserError::Transport("The browser response was incomplete.".to_owned()))?,
        };
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .map_err(|_| BrowserError::Backend("Invalid browser response.".to_owned()))
    }

    async fn resolve_profile_id(&self, name: &str, cancel: &CancelToken) -> Result<Option<String>> {
        let profiles = self.list_profiles(cancel).await?;
        Ok(profiles.into_iter().find(|p| p.name == name).map(|p| p.id))
    }

    async fn wait_instance_running(
        &self,
        instance_id: &str,
        cancel: &CancelToken,
    ) -> Result<BackendInstance> {
        let deadline = Instant::now() + INSTANCE_READY_TIMEOUT;
        let path = format!("/instances/{}", url_segment(instance_id));
        while Instant::now() < deadline {
            if cancel.is_cancelled() {
                return Err(BrowserError::Cancelled);
            }
            let val = self.request_json(Method::GET, &path, None, cancel).await?;
            let status = val
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("starting")
                .to_owned();
            if status == "running" {
                let profile_dir_name = val
                    .get("profileName")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("profileId").and_then(Value::as_str))
                    .map(str::to_owned);
                if let Some(ref pdir) = profile_dir_name {
                    self.instance_profiles
                        .write()
                        .await
                        .insert(instance_id.to_owned(), pdir.clone());
                }
                return Ok(BackendInstance {
                    id: instance_id.to_owned(),
                    profile: val
                        .get("profileName")
                        .and_then(Value::as_str)
                        .filter(|p| validate_identifier(p, "profile").is_ok())
                        .map(str::to_owned),
                    status,
                });
            }
            if status == "error" || status == "stopped" {
                let err_msg = val
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("instance failed to start");
                return Err(BrowserError::Backend(format!(
                    "pinchtab instance '{instance_id}' entered status '{status}': {err_msg}"
                )));
            }
            tokio::select! {
                () = cancel.cancelled() => return Err(BrowserError::Cancelled),
                () = tokio::time::sleep(INSTANCE_POLL_INTERVAL) => {}
            }
        }
        Err(BrowserError::Backend(format!(
            "pinchtab instance '{instance_id}' did not reach running status within {}s",
            INSTANCE_READY_TIMEOUT.as_secs()
        )))
    }

    async fn read_capture_image_checked(&self, path_str: &str) -> Result<Bytes> {
        let raw_path = PathBuf::from(path_str);
        let canonical = raw_path.canonicalize().map_err(|err| {
            BrowserError::Backend(format!(
                "capture image path '{path_str}' is unreadable: {err}"
            ))
        })?;
        let allowed_root = self.layout.root();
        if !canonical.starts_with(allowed_root) {
            return Err(BrowserError::Forbidden(format!(
                "capture image path '{}' escapes browser data directory",
                canonical.display()
            )));
        }
        let bytes = tokio::fs::read(&canonical).await?;
        let _ = tokio::fs::remove_file(&canonical).await;
        Ok(Bytes::from(bytes))
    }

    async fn stage_upload_into_instance(
        &self,
        tab_id: &str,
        rel_path: &str,
    ) -> Result<(String, Option<PathBuf>)> {
        let src = self.layout.pinchtab_dir().join(rel_path);
        let file_name = src.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
            BrowserError::InvalidArgument("invalid staged upload filename".to_owned())
        })?;
        let inst_id = self.tab_instances.read().await.get(tab_id).cloned();
        let prof_name = match inst_id {
            Some(ref id) => self.instance_profiles.read().await.get(id).cloned(),
            None => None,
        };
        if let Some(pdir) = prof_name {
            let inst_uploads = self
                .layout
                .profiles_dir()
                .join(pdir)
                .join(".pinchtab-state")
                .join("uploads");
            ensure_dir_0700(&inst_uploads)?;
            let dst = inst_uploads.join(file_name);
            tokio::fs::copy(&src, &dst).await?;
            return Ok((format!("uploads/{file_name}"), Some(dst)));
        }
        Ok((rel_path.to_owned(), None))
    }
}

#[async_trait]
impl BrowserBackend for PinchTabBackend {
    fn kind(&self) -> &'static str {
        "pinchtab"
    }

    async fn health(&self, cancel: &CancelToken) -> Result<BackendHealth> {
        let val = self
            .request_json(Method::GET, "/health", None, cancel)
            .await?;
        let status = val.get("status").and_then(Value::as_str).unwrap_or("ok");
        let version = val
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(BackendHealth {
            backend: "pinchtab".to_owned(),
            healthy: status == "ok" || status == "healthy",
            version,
        })
    }

    async fn list_profiles(&self, cancel: &CancelToken) -> Result<Vec<BackendProfile>> {
        let val = self
            .request_json(Method::GET, "/profiles", None, cancel)
            .await?;
        let Some(arr) = val.as_array() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            out.push(BackendProfile {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
        Ok(out)
    }

    async fn create_profile(&self, name: &str, cancel: &CancelToken) -> Result<BackendProfile> {
        validate_identifier(name, "profile")?;
        if let Some(existing_id) = self.resolve_profile_id(name, cancel).await? {
            return Ok(BackendProfile {
                id: existing_id,
                name: name.to_owned(),
            });
        }
        let val = self
            .request_json(
                Method::POST,
                "/profiles",
                Some(json!({ "name": name })),
                cancel,
            )
            .await?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::Backend("pinchtab POST /profiles missing 'id'".to_owned())
            })?
            .to_owned();
        Ok(BackendProfile {
            id,
            name: name.to_owned(),
        })
    }

    async fn delete_profile(&self, name: &str, cancel: &CancelToken) -> Result<()> {
        validate_identifier(name, "profile")?;
        let Some(id) = self.resolve_profile_id(name, cancel).await? else {
            return Err(BrowserError::NotFound(format!("unknown profile '{name}'")));
        };
        let path = format!("/profiles/{}", url_segment(&id));
        let _ = self
            .request_json(Method::DELETE, &path, None, cancel)
            .await?;
        Ok(())
    }

    async fn start_instance(
        &self,
        profile: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<BackendInstance> {
        let mut body = Map::new();
        body.insert("mode".to_owned(), json!("headless"));
        if let Some(name) = profile {
            let prof_id = match self.resolve_profile_id(name, cancel).await? {
                Some(id) => id,
                None => self.create_profile(name, cancel).await?.id,
            };
            body.insert("profileId".to_owned(), json!(prof_id));
        }

        let val = self
            .request_json(
                Method::POST,
                "/instances/start",
                Some(Value::Object(body)),
                cancel,
            )
            .await?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::Backend("pinchtab POST /instances/start missing 'id'".to_owned())
            })?
            .to_owned();
        self.wait_instance_running(&id, cancel).await
    }

    async fn attach_cdp(&self, cdp_url: &str, cancel: &CancelToken) -> Result<BackendInstance> {
        let val = self
            .request_json(
                Method::POST,
                "/instances/attach",
                Some(json!({ "cdpUrl": cdp_url })),
                cancel,
            )
            .await?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                BrowserError::Backend("pinchtab POST /instances/attach missing 'id'".to_owned())
            })?
            .to_owned();
        self.wait_instance_running(&id, cancel).await
    }

    async fn stop_instance(&self, instance_id: &str, cancel: &CancelToken) -> Result<()> {
        let path = format!("/instances/{}/stop", url_segment(instance_id));
        let _ = self.request(Method::POST, &path, None, cancel).await?;
        self.instance_profiles.write().await.remove(instance_id);
        self.tab_instances
            .write()
            .await
            .retain(|_, inst| inst != instance_id);
        Ok(())
    }

    async fn list_instances(&self, cancel: &CancelToken) -> Result<Vec<BackendInstance>> {
        let val = self
            .request_json(Method::GET, "/instances", None, cancel)
            .await?;
        let Some(arr) = val.as_array() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            let profile = item
                .get("profileName")
                .and_then(Value::as_str)
                .filter(|p| validate_identifier(p, "profile").is_ok())
                .map(str::to_owned);
            out.push(BackendInstance {
                id: id.to_owned(),
                profile,
                status,
            });
        }
        Ok(out)
    }

    async fn open_tab(
        &self,
        instance_id: &str,
        url: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<BackendTab> {
        let path = format!("/instances/{}/tabs/open", url_segment(instance_id));
        let target_url = url.unwrap_or("about:blank");
        let val = self
            .request_json(
                Method::POST,
                &path,
                Some(json!({ "url": target_url })),
                cancel,
            )
            .await?;
        let tab_id = val
            .get("tabId")
            .or_else(|| val.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Backend("pinchtab tabs/open missing 'tabId'".to_owned()))?
            .to_owned();
        let resolved_url = val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(target_url)
            .to_owned();
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.tab_instances
            .write()
            .await
            .insert(tab_id.clone(), instance_id.to_owned());
        Ok(BackendTab {
            tab_id,
            url: resolved_url,
            title,
        })
    }

    async fn close_tab(&self, tab_id: &str, cancel: &CancelToken) -> Result<()> {
        let path = format!("/tabs/{}/close", url_segment(tab_id));
        let _ = self.request(Method::POST, &path, None, cancel).await?;
        self.tab_instances.write().await.remove(tab_id);
        Ok(())
    }

    async fn list_tabs(&self, instance_id: &str, cancel: &CancelToken) -> Result<Vec<BackendTab>> {
        let path = format!("/instances/{}/tabs?fresh=1", url_segment(instance_id));
        let result = self.request_json(Method::GET, &path, None, cancel).await?;
        let invalid =
            || BrowserError::Backend("The browser returned an incomplete tab list.".to_owned());
        let tabs = result.as_array().ok_or_else(invalid)?;
        let mut out = Vec::with_capacity(tabs.len());
        for entry in tabs {
            let tab_id = entry
                .get("id")
                .or_else(|| entry.get("tabId"))
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .ok_or_else(invalid)?;
            if entry["instanceId"] != instance_id {
                return Err(invalid());
            }
            out.push(BackendTab {
                tab_id: tab_id.to_owned(),
                url: entry["url"].as_str().ok_or_else(invalid)?.to_owned(),
                title: entry["title"].as_str().unwrap_or_default().to_owned(),
            });
        }
        let mut tab_map = self.tab_instances.write().await;
        for tab in &out {
            tab_map.insert(tab.tab_id.clone(), instance_id.to_owned());
        }
        Ok(out)
    }

    async fn navigate(&self, tab_id: &str, url: &str, cancel: &CancelToken) -> Result<BackendTab> {
        let path = format!("/tabs/{}/navigate", url_segment(tab_id));
        let val = self
            .request_json(Method::POST, &path, Some(json!({ "url": url })), cancel)
            .await?;
        let resolved_url = val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(url)
            .to_owned();
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(BackendTab {
            tab_id: tab_id.to_owned(),
            url: resolved_url,
            title,
        })
    }

    async fn tab_url(&self, tab_id: &str, cancel: &CancelToken) -> Result<String> {
        let path = format!("/tabs/{}/url", url_segment(tab_id));
        let result = self.request_json(Method::GET, &path, None, cancel).await?;
        result["url"]
            .as_str()
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| BrowserError::Backend("The current tab URL is unavailable.".to_owned()))
    }

    async fn active_frame_url(&self, tab_id: &str, cancel: &CancelToken) -> Result<Option<String>> {
        let path = format!("/tabs/{}/frame", url_segment(tab_id));
        let frame = self.request_json(Method::GET, &path, None, cancel).await?;
        let unknown_frame = || {
            BrowserError::Forbidden(
                "Cannot verify the active frame. No credential was entered.".to_owned(),
            )
        };
        let frame_url = if frame["scoped"].as_bool().ok_or_else(unknown_frame)? {
            let url = frame["frame"]["frameUrl"]
                .as_str()
                .or_else(|| frame["current"]["frameUrl"].as_str())
                .filter(|url| !url.is_empty())
                .ok_or_else(unknown_frame)?;
            Some(url.to_owned())
        } else {
            None
        };
        Ok(frame_url)
    }

    #[allow(clippy::too_many_lines)]
    async fn snapshot(
        &self,
        tab_id: &str,
        mode: SnapshotMode,
        diff: bool,
        selector: Option<&str>,
        full_page: bool,
        quality: Option<u8>,
        cancel: &CancelToken,
    ) -> Result<BackendSnapshot> {
        let q = quality.unwrap_or(75).clamp(20, 100);
        let tid = url_segment(tab_id);
        match mode {
            SnapshotMode::Interactive | SnapshotMode::Full => {
                let filter = if mode == SnapshotMode::Interactive {
                    "interactive"
                } else {
                    "all"
                };
                let mut path = format!("/tabs/{tid}/snapshot?filter={filter}&format=compact");
                if diff {
                    path.push_str("&diff=true");
                }
                if let Some(sel) = selector {
                    path.push_str("&selector=");
                    path.push_str(&url_query_value(sel));
                }
                let resp = self.request(Method::GET, &path, None, cancel).await?;
                let idpi_warning = extract_idpi_notice(resp.headers());
                let body = resp.text().await.map_err(|err| {
                    BrowserError::Transport(format!("read snapshot response: {err}"))
                })?;
                let (title, url) = parse_snapshot_header(&body);
                Ok(BackendSnapshot {
                    url,
                    title,
                    content: Some(body),
                    binary: None,
                    idpi_warning,
                })
            }
            SnapshotMode::Text => {
                let path = format!("/tabs/{tid}/text");
                let resp = self.request(Method::GET, &path, None, cancel).await?;
                let idpi_warning = extract_idpi_notice(resp.headers());
                let val: Value = resp.json().await.map_err(|err| {
                    BrowserError::Backend(format!("decode text snapshot JSON: {err}"))
                })?;
                let content = val
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let url = val
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let title = val
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                Ok(BackendSnapshot {
                    url,
                    title,
                    content: Some(content),
                    binary: None,
                    idpi_warning,
                })
            }
            SnapshotMode::Screenshot => {
                let mut path = format!("/tabs/{tid}/screenshot?raw=true&quality={q}");
                if full_page {
                    path.push_str("&fullPage=true");
                }
                if let Some(sel) = selector {
                    path.push_str("&selector=");
                    path.push_str(&url_query_value(sel));
                }
                let resp = self.request(Method::GET, &path, None, cancel).await?;
                let idpi_warning = extract_idpi_notice(resp.headers());
                let mime = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map_or_else(
                        || "image/jpeg".to_owned(),
                        |s| {
                            s.split(';')
                                .next()
                                .unwrap_or("image/jpeg")
                                .trim()
                                .to_owned()
                        },
                    );
                let bytes = resp.bytes().await.map_err(|err| {
                    BrowserError::Transport(format!("read screenshot bytes: {err}"))
                })?;
                Ok(BackendSnapshot {
                    url: String::new(),
                    title: String::new(),
                    content: None,
                    binary: Some((bytes, mime)),
                    idpi_warning,
                })
            }
            SnapshotMode::Capture => {
                let mut path =
                    format!("/tabs/{tid}/capture?filter=interactive&format=jpeg&quality={q}");
                if let Some(sel) = selector {
                    path.push_str("&selector=");
                    path.push_str(&url_query_value(sel));
                }
                let resp = self.request(Method::GET, &path, None, cancel).await?;
                let idpi_warning = extract_idpi_notice(resp.headers());
                let val: Value = resp
                    .json()
                    .await
                    .map_err(|err| BrowserError::Backend(format!("decode capture JSON: {err}")))?;
                let url = val
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let title = val
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let compact = render_capture_nodes(&val);
                let binary = if let Some(img_path) = val
                    .get("image")
                    .and_then(|img| img.get("path"))
                    .and_then(Value::as_str)
                {
                    let format = val
                        .get("image")
                        .and_then(|img| img.get("format"))
                        .and_then(Value::as_str)
                        .unwrap_or("jpeg");
                    let mime = if format.eq_ignore_ascii_case("png") {
                        "image/png".to_owned()
                    } else {
                        "image/jpeg".to_owned()
                    };
                    let bytes = self.read_capture_image_checked(img_path).await?;
                    Some((bytes, mime))
                } else {
                    None
                };
                Ok(BackendSnapshot {
                    url,
                    title,
                    content: Some(compact),
                    binary,
                    idpi_warning,
                })
            }
            SnapshotMode::Pdf => {
                let path = format!("/tabs/{tid}/pdf?raw=true");
                let resp = self.request(Method::GET, &path, None, cancel).await?;
                let idpi_warning = extract_idpi_notice(resp.headers());
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|err| BrowserError::Transport(format!("read pdf bytes: {err}")))?;
                Ok(BackendSnapshot {
                    url: String::new(),
                    title: String::new(),
                    content: None,
                    binary: Some((bytes, "application/pdf".to_owned())),
                    idpi_warning,
                })
            }
        }
    }

    async fn action(
        &self,
        tab_id: &str,
        step: &ActStep,
        cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        let payload = match step {
            ActStep::Type {
                r#ref,
                selector,
                text,
            }
            | ActStep::InsertText {
                r#ref,
                selector,
                text,
            } => {
                if r#ref.is_some() || selector.is_some() {
                    let focus = element_action("focus", r#ref.as_deref(), selector.as_deref());
                    if self.post_action(tab_id, focus, cancel).await? != ActionEffect::Completed {
                        return Err(BrowserError::Conflict {
                            code: "navigation_changed".to_owned(),
                            message: "The page changed during focus. No text was sent.".to_owned(),
                        });
                    }
                }
                let kind = if matches!(step, ActStep::Type { .. }) {
                    "keyboard-type"
                } else {
                    "keyboard-inserttext"
                };
                json!({ "kind": kind, "text": text })
            }
            ActStep::Wait {
                ms,
                selector,
                text,
                url,
            } => {
                return self
                    .wait_for_page(
                        tab_id,
                        *ms,
                        selector.as_deref(),
                        text.as_deref(),
                        url.as_deref(),
                        cancel,
                    )
                    .await;
            }
            ActStep::Back | ActStep::Forward => {
                let direction = step.operation();
                let path = format!("/tabs/{}/{direction}", url_segment(tab_id));
                let result = self.request_json(Method::POST, &path, None, cancel).await?;
                if result["tabId"] != tab_id || !result["url"].is_string() {
                    return Err(unconfirmed_action());
                }
                return Ok(ActionEffect::Navigated);
            }
            ActStep::Dialog {
                accept,
                prompt_text,
            } => {
                let path = format!("/tabs/{}/dialog", url_segment(tab_id));
                let payload = json!({ "action": if *accept { "accept" } else { "dismiss" }, "text": prompt_text });
                let result = self
                    .request_json(Method::POST, &path, Some(payload), cancel)
                    .await?;
                if result["handled"] != true {
                    return Err(unconfirmed_action());
                }
                return Ok(ActionEffect::Completed);
            }
            _ => actions::input_payload(step)?,
        };
        self.post_action(tab_id, payload, cancel).await
    }

    async fn fill_secret(
        &self,
        tab_id: &str,
        target_ref: Option<&str>,
        selector: Option<&str>,
        value: &str,
        cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        let payload = actions::fill_action(target_ref, selector, value);
        self.post_action(tab_id, payload, cancel).await
    }

    async fn upload(
        &self,
        tab_id: &str,
        selector: &str,
        source: BackendUploadSource,
        cancel: &CancelToken,
    ) -> Result<()> {
        let path = format!("/tabs/{}/upload", url_segment(tab_id));
        let (body, cleanup_copy) = match source {
            BackendUploadSource::DataUri(uri) => (
                json!({
                    "selector": selector,
                    "files": [uri],
                }),
                None,
            ),
            BackendUploadSource::RelativePath(rel) => {
                let (effective_rel, staged_copy) =
                    self.stage_upload_into_instance(tab_id, &rel).await?;
                (
                    json!({
                        "selector": selector,
                        "paths": [effective_rel],
                    }),
                    staged_copy,
                )
            }
        };

        let result = self
            .request_json(Method::POST, &path, Some(body), cancel)
            .await;
        if let Some(copy_path) = cleanup_copy {
            let _ = tokio::fs::remove_file(copy_path).await;
        }
        let receipt = result?;
        if receipt["status"] != "ok" || receipt["files"] != 1 {
            return Err(unconfirmed_action());
        }
        Ok(())
    }

    async fn download(
        &self,
        tab_id: &str,
        url: &str,
        cancel: &CancelToken,
    ) -> Result<BackendDownload> {
        let path = format!(
            "/tabs/{}/download?url={}&raw=true",
            url_segment(tab_id),
            url_query_value(url)
        );
        let resp = self.request(Method::GET, &path, None, cancel).await?;
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_owned());
        let filename = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition_filename);
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| BrowserError::Transport(format!("read download payload: {err}")))?;
        Ok(BackendDownload {
            bytes,
            content_type,
            filename,
        })
    }

    async fn inspect(
        &self,
        tab_id: &str,
        kind: InspectKind,
        expr: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Value> {
        match kind {
            InspectKind::Console => {
                let path = format!("/console?limit=100&tabId={}", url_query_value(tab_id));
                self.request_json(Method::GET, &path, None, cancel).await
            }
            InspectKind::Errors => {
                let path = format!("/errors?limit=100&tabId={}", url_query_value(tab_id));
                self.request_json(Method::GET, &path, None, cancel).await
            }
            InspectKind::Network => {
                let path = format!("/tabs/{}/network?limit=100", url_segment(tab_id));
                self.request_json(Method::GET, &path, None, cancel).await
            }
            InspectKind::Eval => {
                let expression = expr.ok_or_else(|| {
                    BrowserError::InvalidArgument("eval requires 'expr'".to_owned())
                })?;
                let path = format!("/tabs/{}/evaluate", url_segment(tab_id));
                self.request_json(
                    Method::POST,
                    &path,
                    Some(json!({ "expression": expression })),
                    cancel,
                )
                .await
            }
        }
    }

    async fn handoff_pause(
        &self,
        tab_id: &str,
        reason: &str,
        cancel: &CancelToken,
    ) -> Result<TabStatus> {
        let path = format!("/tabs/{}/handoff", url_segment(tab_id));
        let val = self
            .request_json(
                Method::POST,
                &path,
                Some(json!({ "reason": reason })),
                cancel,
            )
            .await?;
        parse_handoff_status(&val, tab_id, Some(true))
    }

    async fn handoff_status(&self, tab_id: &str, cancel: &CancelToken) -> Result<TabStatus> {
        let path = format!("/tabs/{}/handoff", url_segment(tab_id));
        let val = self.request_json(Method::GET, &path, None, cancel).await?;
        parse_handoff_status(&val, tab_id, None)
    }

    async fn handoff_resume(&self, tab_id: &str, cancel: &CancelToken) -> Result<TabStatus> {
        let path = format!("/tabs/{}/resume", url_segment(tab_id));
        let val = self.request_json(Method::POST, &path, None, cancel).await?;
        parse_handoff_status(&val, tab_id, Some(false))
    }

    async fn clear_cookies(&self, tab_id: &str, cancel: &CancelToken) -> Result<()> {
        let path = format!("/tabs/{}/cookies", url_segment(tab_id));
        let reply = self
            .request_json(Method::DELETE, &path, None, cancel)
            .await?;
        if reply["status"] != "cleared" {
            return Err(BrowserError::Backend(
                "Cookie removal was not confirmed.".to_owned(),
            ));
        }
        Ok(())
    }

    async fn state_list(&self, _cancel: &CancelToken) -> Result<Vec<BrowserStateSummary>> {
        let dir = self.layout.states_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("enc") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if validate_identifier(stem, "state").is_err() {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(m) if m.is_file() => m,
                _ => continue,
            };
            out.push(BrowserStateSummary {
                name: stem.to_owned(),
                encrypted: true,
                size_bytes: Some(meta.len()),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn state_save(&self, tab_id: &str, name: &str, cancel: &CancelToken) -> Result<()> {
        validate_identifier(name, "state")?;
        let tid = url_segment(tab_id);
        let cookies_val = self
            .request_json(Method::GET, &format!("/tabs/{tid}/cookies"), None, cancel)
            .await?;
        let storage_val = self
            .request_json(Method::GET, &format!("/tabs/{tid}/storage"), None, cancel)
            .await
            .unwrap_or_else(|_| json!({}));
        let url = cookies_val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let cookies = cookies_val
            .get("cookies")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let local_storage = extract_storage_entries(&storage_val, "local");
        let session_storage = extract_storage_entries(&storage_val, "session");

        let snapshot = SealedBrowserState {
            version: 1,
            saved_at_ms: unix_now_ms(),
            url,
            cookies,
            local_storage,
            session_storage,
        };
        let plaintext = Zeroizing::new(serde_json::to_vec(&snapshot).map_err(|err| {
            BrowserError::Vault(format!("serialize browser state '{name}': {err}"))
        })?);
        let sealed = self.master_key.encrypt_state(name, &plaintext)?;
        let path = self.layout.state_file_path(name)?;
        write_file_atomic_0600(&path, &sealed)?;
        Ok(())
    }

    async fn state_load(&self, tab_id: &str, name: &str, cancel: &CancelToken) -> Result<()> {
        validate_identifier(name, "state")?;
        let path = self.layout.state_file_path(name)?;
        let Some(raw) = read_secret_file_checked(&path, MAX_STATE_FILE_BYTES)? else {
            return Err(BrowserError::NotFound(format!(
                "saved browser state '{name}' not found"
            )));
        };
        let plaintext = self.master_key.decrypt_state(name, &raw)?;
        let snapshot: SealedBrowserState = serde_json::from_slice(&plaintext)
            .map_err(|err| BrowserError::Vault(format!("decode browser state '{name}': {err}")))?;
        drop(plaintext);

        let tid = url_segment(tab_id);
        if !snapshot.cookies.is_empty() {
            let mut body = Map::new();
            if !snapshot.url.is_empty() {
                body.insert("url".to_owned(), json!(snapshot.url));
            }
            body.insert("cookies".to_owned(), Value::Array(snapshot.cookies));
            let _ = self
                .request_json(
                    Method::POST,
                    &format!("/tabs/{tid}/cookies"),
                    Some(Value::Object(body)),
                    cancel,
                )
                .await?;
        }

        for entry in snapshot.local_storage {
            let _ = self
                .request_json(
                    Method::POST,
                    &format!("/tabs/{tid}/storage"),
                    Some(json!({ "type": "local", "key": entry.key, "value": entry.value })),
                    cancel,
                )
                .await;
        }
        for entry in snapshot.session_storage {
            let _ = self
                .request_json(
                    Method::POST,
                    &format!("/tabs/{tid}/storage"),
                    Some(json!({ "type": "session", "key": entry.key, "value": entry.value })),
                    cancel,
                )
                .await;
        }
        Ok(())
    }

    async fn state_delete(&self, name: &str, _cancel: &CancelToken) -> Result<()> {
        let path = self.layout.state_file_path(name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(BrowserError::NotFound(
                format!("saved browser state '{name}' not found"),
            )),
            Err(err) => Err(BrowserError::Io(err)),
        }
    }

    async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        if let Some(handle) = self.watcher_handle.lock().await.take() {
            handle.abort();
            let _ = handle.await;
        }
        // Best-effort graceful HTTP shutdown before signaling the process group.
        let _ = self
            .http
            .post(format!("{}/shutdown", self.base_url))
            .timeout(Duration::from_secs(2))
            .send()
            .await;

        if let Some(mut child) = self.child.lock().await.take() {
            #[cfg(unix)]
            {
                let _ = child.signal(libc::SIGTERM);
            }
            if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
                .await
                .is_err()
            {
                let _ = Box::into_pin(child.kill()).await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            }
        }
        debug!(port = self.port, "pinchtab backend stopped");
    }
}

#[derive(Serialize, Deserialize)]
struct StorageKv {
    key: String,
    value: String,
}

#[derive(Serialize, Deserialize)]
struct SealedBrowserState {
    version: u8,
    saved_at_ms: i64,
    url: String,
    cookies: Vec<Value>,
    local_storage: Vec<StorageKv>,
    session_storage: Vec<StorageKv>,
}

fn extract_storage_entries(val: &Value, key: &str) -> Vec<StorageKv> {
    val.get(key)
        .and_then(Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let k = item.get("key").and_then(Value::as_str)?;
                    let v = item
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    Some(StorageKv {
                        key: k.to_owned(),
                        value: v.to_owned(),
                    })
                })
                .collect()
        })
}

fn parse_handoff_status(
    val: &Value,
    tab_id: &str,
    expected_pause: Option<bool>,
) -> Result<TabStatus> {
    let unknown = || {
        BrowserError::Backend("The browser did not confirm the tab's handoff status.".to_owned())
    };
    let status = match val["status"].as_str() {
        Some("active") => TabStatus::Active,
        Some("paused_handoff") => TabStatus::PausedHandoff {
            reason: val["reason"]
                .as_str()
                .unwrap_or("manual_handoff")
                .to_owned(),
        },
        _ => return Err(unknown()),
    };
    if val["tabId"] != tab_id || expected_pause.is_some_and(|paused| paused != status.is_paused()) {
        return Err(unknown());
    }
    Ok(status)
}

// A backend message can echo a URL, input value or page text. Map known codes to
// local recovery guidance and keep the response body out of tool errors.
async fn map_pinchtab_error(response: Response) -> BrowserError {
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or_default();
    let code = body["code"].as_str().unwrap_or_default();
    match (status, code) {
        (StatusCode::CONFLICT, "tab_paused_handoff") => BrowserError::Conflict {
            code: "tab_paused_handoff".to_owned(),
            message: "This tab is paused for human input. Wait for handoff to resume.".to_owned(),
        },
        (StatusCode::CONFLICT, "navigation_changed") => BrowserError::Conflict {
            code: "navigation_changed".to_owned(),
            message: "The page changed during the action. Check the destination before continuing."
                .to_owned(),
        },
        (
            _,
            "vocab_superseded"
            | "submit_target_not_found"
            | "ref_not_found"
            | "target_not_found"
            | "invalid_submit_target",
        ) => BrowserError::NotFound(
            "The target is no longer available. Take a new snapshot and use its current ref."
                .to_owned(),
        ),
        (_, "dialog_blocked") => BrowserError::Conflict {
            code: "dialog_blocked".to_owned(),
            message: "A dialog needs attention. Use the dialog step to accept or dismiss it."
                .to_owned(),
        },
        (_, "action_failed" | "submit_post_state_failed") => unconfirmed_action(),
        (_, "submit_pre_state_failed") => BrowserError::Backend(
            "Could not read the page before clicking. No click was sent.".to_owned(),
        ),
        (_, "tab_not_found") => {
            BrowserError::NotFound("The tab closed. List open tabs to continue.".to_owned())
        }
        (StatusCode::NOT_FOUND, _) => {
            BrowserError::NotFound("The requested browser target was not found.".to_owned())
        }
        (StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED, _) => {
            BrowserError::Forbidden("Browser policy blocked this request.".to_owned())
        }
        (StatusCode::BAD_REQUEST, _) => BrowserError::InvalidArgument(
            "The browser rejected the input. Check the operation and its target.".to_owned(),
        ),
        _ => BrowserError::Backend("The browser could not confirm the request.".to_owned()),
    }
}

fn extract_idpi_notice(headers: &HeaderMap) -> Option<IdpiNotice> {
    let warning = headers
        .get("x-idpi-warning")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)?;
    let pattern = headers
        .get("x-idpi-pattern")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(IdpiNotice { pattern, warning })
}

fn parse_snapshot_header(body: &str) -> (String, String) {
    let Some(first_line) = body.lines().next() else {
        return (String::new(), String::new());
    };
    let Some(rest) = first_line.strip_prefix("# ") else {
        return (String::new(), String::new());
    };
    // Titles can contain the separator. Optional frame and diff metadata follow the URL.
    for (index, delimiter) in rest.rmatch_indices(" | ") {
        let field = rest[index + delimiter.len()..]
            .split(" | ")
            .next()
            .unwrap_or_default()
            .trim();
        if url::Url::parse(field)
            .is_ok_and(|url| matches!(url.scheme(), "https" | "http" | "about"))
        {
            return (rest[..index].trim().to_owned(), field.to_owned());
        }
    }
    (String::new(), String::new())
}

fn render_capture_nodes(val: &Value) -> String {
    use std::fmt::Write as _;

    let title = val.get("title").and_then(Value::as_str).unwrap_or_default();
    let url = val.get("url").and_then(Value::as_str).unwrap_or_default();
    let nodes = val
        .get("snapshot")
        .and_then(|s| s.get("nodes"))
        .and_then(Value::as_array);
    let mut out = format!("# {title} | {url}\n");
    if let Some(list) = nodes {
        for node in list {
            let r = node.get("ref").and_then(Value::as_str).unwrap_or("-");
            let role = node.get("role").and_then(Value::as_str).unwrap_or("node");
            let name = node
                .get("name")
                .or_else(|| node.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let value = node.get("value").and_then(Value::as_str);
            let _ = write!(out, "[{r}] {role}");
            if !name.is_empty() {
                let _ = write!(out, " \"{name}\"");
            }
            if let Some(v) = value
                && !v.is_empty()
            {
                let _ = write!(out, " val=\"{v}\"");
            }
            out.push('\n');
        }
    }
    out
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(raw) = trimmed.strip_prefix("filename=") {
            let unquoted = raw.trim().trim_matches('"').trim_matches('\'');
            if !unquoted.is_empty() {
                return Some(unquoted.to_owned());
            }
        }
    }
    None
}

fn collect_trusted_cidrs(allow_internal_hosts: &[String]) -> Vec<String> {
    let mut cidrs = Vec::new();
    for raw in allow_internal_hosts {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if item.contains('/') {
            cidrs.push(item.to_owned());
            continue;
        }
        let Ok(rule) = crate::security::InternalHostRule::parse(item) else {
            continue;
        };
        if rule.host == "localhost" || rule.host.strip_suffix(".localhost").is_some() {
            cidrs.push("127.0.0.1/32".to_owned());
            cidrs.push("::1/128".to_owned());
        } else if let Ok(ip) = rule.host.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(v4) => cidrs.push(format!("{v4}/32")),
                IpAddr::V6(v6) => cidrs.push(format!("{v6}/128")),
            }
        }
    }
    cidrs.sort();
    cidrs.dedup();
    cidrs
}

fn build_chromium_extra_flags(config: &BrowserConfig) -> String {
    let mut flags: Vec<&str> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        flags.push("--password-store=basic");
        flags.push("--use-mock-keychain");
    }
    if config.chromium_no_sandbox {
        flags.push("--no-sandbox");
        flags.push("--disable-dev-shm-usage");
    }
    flags.join(" ")
}

fn resolve_pinchtab_binary(configured: &Path) -> Result<PathBuf> {
    if configured.components().count() > 1 || configured.is_absolute() {
        if configured.is_file() {
            return Ok(configured.to_path_buf());
        }
        return Err(BrowserError::InvalidArgument(format!(
            "configured pinchtab binary '{}' does not exist",
            configured.display()
        )));
    }
    let name = configured.to_str().unwrap_or("pinchtab");
    if let Some(found) = crate::env::find_binary_in_path(name) {
        return Ok(found);
    }
    Err(BrowserError::Backend(format!(
        "pinchtab binary '{name}' not found on PATH; install pinchtab or pass --pinchtab-bin / OMACHINE_BROWSER_PINCHTAB_BIN"
    )))
}

fn generate_bearer_token() -> Zeroizing<String> {
    let mut raw = [0_u8; 32];
    rand::rng().fill_bytes(&mut raw);
    Zeroizing::new(URL_SAFE_NO_PAD.encode(raw))
}

fn pick_free_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    Ok(listener.local_addr()?.port())
}

fn pick_free_port_range(span: u16) -> Result<u16> {
    for _ in 0..32 {
        let mut raw = [0_u8; 2];
        rand::rng().fill_bytes(&mut raw);
        let base: u16 = 20_000 + (u16::from_le_bytes(raw) % 35_000);
        let mut ok = true;
        for offset in 0..span.min(8) {
            if TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, base + offset))).is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            return Ok(base);
        }
    }
    pick_free_loopback_port()
}

fn url_segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

fn url_query_value(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

fn unix_now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}
