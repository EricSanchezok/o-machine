// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ephemeral loopback HTTP/1.1 capability bridge (`127.0.0.1:0`) backing `om-call` inside
//! sandboxed Bot `exec` processes with per-process 256-bit tokens, token-bucket rate limiting,
//! confined workspace blob bridging, and cross-platform `om-call` multicall binary materialization.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proto::capability::{
    InvocationSurface, decode_capability_name, derive_cli_group_aliases,
    format_cli_capability_command,
};
use proto::control::{BotCapabilityInvokeRequest, BotTalkRequest};
use proto::event::{Part, Priority};
use proto::{BlobId, BotId, Value};
use rand::Rng as _;
use sdk::{CancelToken, OMachineClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, warn};
use zeroize::Zeroizing;

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::contract::{Result, WorkspaceError};
use crate::path::WorkspaceDirs;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_NOTIFY_TEXT_BYTES: usize = 8 * 1024;
const MAX_RATE_WAIT: Duration = Duration::from_millis(500);

const INVOKE_BUCKET_CAPACITY: f64 = 20.0;
const INVOKE_BUCKET_REFILL_PER_SEC: f64 = 5.0;
const NOTIFY_BUCKET_CAPACITY: f64 = 3.0;
const NOTIFY_BUCKET_REFILL_PER_SEC: f64 = 0.2;

/// Resolved entry returned by `GET /v1/list` for `om-call` discovery, `--help`, and dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeCapabilityItem {
    /// Full encoded kernel capability name (e.g. `"ext_embodied_b_minecraft__query"` or `"talk"`).
    pub name: String,
    /// Owning capability group name (e.g. `"ext_embodied_b_minecraft"` or `"kernel"`).
    pub group: String,
    /// Collision-free short group alias (`None` for `"kernel"` built-ins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Raw capability name inside its group (e.g. `"query"`).
    pub raw_name: String,
    /// Canonical `om-call` command fragment (e.g. `"minecraft query"` or `"talk"`).
    pub command: String,
    /// Exposure surface (`direct` or `cli_only`).
    #[serde(default)]
    pub surface: InvocationSurface,
    /// Concise model-facing capability description.
    pub description: String,
    /// JSON Schema for capability arguments.
    pub params_schema: Value,
}

/// Response body returned by `GET /v1/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeListResponse {
    /// Target Bot owning this session.
    pub bot_id: BotId,
    /// All active capabilities callable through `om-call`.
    pub capabilities: Vec<BridgeCapabilityItem>,
}

/// Workspace file upload directive attached to `POST /v1/invoke` (`--blob-file field=path`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeBlobFileArg {
    /// Target top-level argument key inside `args`.
    pub field: String,
    /// Workspace-relative or confined absolute file path.
    pub path: String,
    /// When `true`, inserts/appends the uploaded `BlobId` as an array element rather than a scalar.
    #[serde(default)]
    pub as_array: bool,
    /// Optional explicit MIME type override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Optional filename override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Request body accepted by `POST /v1/invoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeInvokeRequest {
    /// Exact encoded capability name resolved by `om-call`.
    pub capability: String,
    /// JSON object arguments (before `blob_files` injection).
    pub args: Value,
    /// Optional confined workspace files uploaded to `BlobStore` and injected into `args`.
    #[serde(default)]
    pub blob_files: Vec<BridgeBlobFileArg>,
    /// Optional confined workspace directory where returned `Part::Blob` assets are saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_blobs_dir: Option<String>,
}

/// Metadata for a returned `Part::Blob` downloaded into the workspace via `--save-blobs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeSavedBlob {
    /// Source `BlobId`.
    pub blob_id: String,
    /// MIME type.
    pub mime: String,
    /// Original filename metadata if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Workspace path written by the bridge.
    pub saved_path: String,
}

/// Response body returned by `POST /v1/invoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeInvokeResponse {
    /// Multimodal output parts returned by the kernel capability.
    pub parts: Vec<Part>,
    /// `true` when the invocation failed.
    pub is_error: bool,
    /// Blobs materialized into the workspace when `save_blobs_dir` was requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_blobs: Vec<BridgeSavedBlob>,
}

/// Request body accepted by `POST /v1/notify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeNotifyRequest {
    /// Alert text delivered to the owning Bot's inbox.
    #[serde(default)]
    pub text: String,
    /// Optional delivery priority (`low`, `normal`, `high`, `urgent`; default `normal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// Optional confined workspace file paths uploaded and attached as blobs.
    #[serde(default)]
    pub blob_files: Vec<String>,
}

/// Response body returned by `POST /v1/notify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeNotifyResponse {
    /// `true` once accepted by the kernel inbox.
    pub delivered: bool,
}

/// Structured bridge error envelope returned on non-2xx HTTP responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeErrorBody {
    /// Machine-readable error code.
    pub code: String,
    /// Actionable error diagnostic.
    pub message: String,
}

/// Materialized `om-call` multicall binary paths exposed on child `PATH` and Landlock RO rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedCallBin {
    /// Directory prepended to child `PATH` containing `om-call` (`om-call.exe`).
    pub bin_dir: PathBuf,
    /// Full path to the materialized `om-call` executable or symlink.
    pub bin_path: PathBuf,
    /// Parent directory of the symlink target (if symlinked) so Linux Landlock permits reading it.
    pub target_dir: Option<PathBuf>,
}

/// Materializes `<bin_dir>/om-call` (outside `.o-machine-server/extensions/` so macOS Seatbelt
/// allows `process-exec*` and Linux Landlock mounts it read-only executable).
pub fn materialize_om_call_bin(bin_dir: &Path, source_exe: &Path) -> Result<MaterializedCallBin> {
    if !source_exe.is_file() {
        return Err(WorkspaceError::InvalidArgument(format!(
            "om-call source executable '{}' does not exist",
            source_exe.display()
        )));
    }
    std::fs::create_dir_all(bin_dir)?;
    let canonical_bin_dir =
        std::fs::canonicalize(bin_dir).unwrap_or_else(|_| bin_dir.to_path_buf());
    let canonical_src =
        std::fs::canonicalize(source_exe).unwrap_or_else(|_| source_exe.to_path_buf());
    let bin_name = if cfg!(windows) {
        "om-call.exe"
    } else {
        "om-call"
    };
    let bin_path = canonical_bin_dir.join(bin_name);

    let must_copy = cfg!(windows) || path_inside_seatbelt_denied_extensions(&canonical_src);
    if !must_copy && try_symlink_unix(&canonical_src, &bin_path) {
        return Ok(MaterializedCallBin {
            bin_dir: canonical_bin_dir,
            bin_path,
            target_dir: canonical_src.parent().map(Path::to_path_buf),
        });
    }

    copy_binary_if_stale(&canonical_src, &bin_path)?;
    Ok(MaterializedCallBin {
        bin_dir: canonical_bin_dir,
        bin_path,
        target_dir: None,
    })
}

fn path_inside_seatbelt_denied_extensions(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.contains(".o-machine-server/extensions") || text.contains(".o-machine-server\\extensions")
}

#[cfg(unix)]
fn try_symlink_unix(target: &Path, link_path: &Path) -> bool {
    if let Ok(existing) = std::fs::read_link(link_path)
        && existing == target
    {
        return true;
    }
    let _ = std::fs::remove_file(link_path);
    std::os::unix::fs::symlink(target, link_path).is_ok()
}

#[cfg(not(unix))]
fn try_symlink_unix(_target: &Path, _link_path: &Path) -> bool {
    false
}

fn copy_binary_if_stale(source: &Path, dest: &Path) -> Result<()> {
    let src_meta = std::fs::metadata(source)?;
    if let Ok(dst_lmeta) = std::fs::symlink_metadata(dest)
        && dst_lmeta.file_type().is_file()
        && dst_lmeta.len() == src_meta.len()
        && let (Ok(sm), Ok(dm)) = (src_meta.modified(), dst_lmeta.modified())
        && dm >= sm
    {
        return Ok(());
    }
    let tmp = dest.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::copy(source, &tmp)?;
    set_executable_permissions(&tmp)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

#[cfg(unix)]
fn set_executable_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

#[derive(Debug)]
struct TokenBucket {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            capacity,
            tokens: capacity,
            refill_per_sec,
            last_refill: Instant::now(),
        }
    }

    fn try_acquire(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        self.last_refill = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            None
        } else {
            let deficit = 1.0 - self.tokens;
            Some(Duration::from_secs_f64(
                (deficit / self.refill_per_sec).max(0.001),
            ))
        }
    }
}

struct CallSession {
    bot_id: BotId,
    dirs: Arc<WorkspaceDirs>,
    proc_id: String,
    cancel: CancelToken,
    invoke_limiter: Mutex<TokenBucket>,
    notify_limiter: Mutex<TokenBucket>,
}

#[derive(Default)]
struct CallSessionRegistry {
    sessions: Mutex<HashMap<String, Arc<CallSession>>>,
}

impl CallSessionRegistry {
    fn insert(&self, token: String, session: Arc<CallSession>) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token, session);
    }

    fn get(&self, token: &str) -> Option<Arc<CallSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
            .cloned()
    }

    fn revoke(&self, token: &str) {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token);
        if let Some(session) = removed {
            session.cancel.cancel();
        }
    }

    fn revoke_all(&self) {
        let drained: Vec<Arc<CallSession>> = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in drained {
            session.cancel.cancel();
        }
    }
}

/// RAII handle binding one child process's ephemeral `OMACHINE_CALL_TOKEN` to its lifetime.
///
/// Dropping this lease immediately revokes the token and cancels any in-flight loopback calls
/// spawned by that process tree.
pub struct CallSessionLease {
    url: String,
    token: Zeroizing<String>,
    registry: Arc<CallSessionRegistry>,
}

impl CallSessionLease {
    /// Loopback HTTP URL injected as `OMACHINE_CALL_URL`.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Per-process 256-bit bearer token injected as `OMACHINE_CALL_TOKEN`.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for CallSessionLease {
    fn drop(&mut self) {
        self.registry.revoke(&self.token);
    }
}

impl std::fmt::Debug for CallSessionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallSessionLease")
            .field("url", &self.url)
            .field("token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Process-local loopback HTTP/1.1 bridge serving `om-call` invocations for Bot `exec` children.
pub struct CallBridge {
    url: String,
    registry: Arc<CallSessionRegistry>,
    shutdown: CancelToken,
}

impl std::fmt::Debug for CallBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallBridge")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl CallBridge {
    /// Binds an ephemeral `127.0.0.1:0` loopback listener and spawns the bridge accept loop on
    /// the current Tokio runtime.
    pub fn start(client: OMachineClient) -> Result<Arc<Self>> {
        let std_listener = StdTcpListener::bind(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            0,
        ))
        .map_err(|err| {
            WorkspaceError::Process(format!("failed to bind om-call loopback bridge: {err}"))
        })?;
        let local_addr = std_listener.local_addr().map_err(|err| {
            WorkspaceError::Process(format!("failed to read om-call bridge local_addr: {err}"))
        })?;
        std_listener.set_nonblocking(true).map_err(|err| {
            WorkspaceError::Process(format!("failed to set om-call listener nonblocking: {err}"))
        })?;
        let listener = TcpListener::from_std(std_listener).map_err(|err| {
            WorkspaceError::Process(format!("failed to adopt om-call tokio listener: {err}"))
        })?;

        let url = format!("http://{local_addr}");
        let registry = Arc::new(CallSessionRegistry::default());
        let shutdown = CancelToken::new();
        let bridge = Arc::new(Self {
            url,
            registry: Arc::clone(&registry),
            shutdown: shutdown.clone(),
        });

        tokio::spawn(run_accept_loop(listener, client, registry, shutdown));
        Ok(bridge)
    }

    /// Loopback HTTP base URL (e.g. `"http://127.0.0.1:54321"`).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Mints an isolated 256-bit ephemeral token scoped strictly to `(bot_id, dirs, proc_id)`.
    #[must_use]
    pub fn mint_session(
        &self,
        bot_id: BotId,
        dirs: Arc<WorkspaceDirs>,
        proc_id: String,
    ) -> CallSessionLease {
        let token = generate_session_token();
        let session = Arc::new(CallSession {
            bot_id,
            dirs,
            proc_id,
            cancel: self.shutdown.child(),
            invoke_limiter: Mutex::new(TokenBucket::new(
                INVOKE_BUCKET_CAPACITY,
                INVOKE_BUCKET_REFILL_PER_SEC,
            )),
            notify_limiter: Mutex::new(TokenBucket::new(
                NOTIFY_BUCKET_CAPACITY,
                NOTIFY_BUCKET_REFILL_PER_SEC,
            )),
        });
        self.registry.insert(token.clone(), session);
        CallSessionLease {
            url: self.url.clone(),
            token: Zeroizing::new(token),
            registry: Arc::clone(&self.registry),
        }
    }

    /// Cancels all active sessions and stops accepting new loopback connections.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
        self.registry.revoke_all();
    }
}

impl Drop for CallBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn generate_session_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(64);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

async fn run_accept_loop(
    listener: TcpListener,
    client: OMachineClient,
    registry: Arc<CallSessionRegistry>,
    shutdown: CancelToken,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = listener.accept() => res,
        };
        let (stream, _peer) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                debug!(error = %err, "om-call bridge accept error");
                continue;
            }
        };
        let client_clone = client.clone();
        let reg_clone = Arc::clone(&registry);
        tokio::spawn(async move {
            handle_connection(stream, client_clone, reg_clone).await;
        });
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    bearer_token: Option<String>,
    body: Vec<u8>,
}

async fn handle_connection(
    mut stream: TcpStream,
    client: OMachineClient,
    registry: Arc<CallSessionRegistry>,
) {
    let req = match tokio::time::timeout(REQUEST_READ_TIMEOUT, read_http_request(&mut stream)).await
    {
        Ok(Ok(req)) => req,
        Ok(Err((status, code, msg))) => {
            let _ = write_json_error(&mut stream, status, code, &msg).await;
            return;
        }
        Err(_) => {
            let _ = write_json_error(&mut stream, 408, "timeout", "request read timed out").await;
            return;
        }
    };

    let Some(token) = req.bearer_token.as_deref() else {
        let _ = write_json_error(
            &mut stream,
            401,
            "unauthorized",
            "missing Authorization bearer token",
        )
        .await;
        return;
    };
    let Some(session) = registry.get(token) else {
        let _ = write_json_error(
            &mut stream,
            401,
            "unauthorized",
            "invalid or expired om-call session token",
        )
        .await;
        return;
    };
    if session.cancel.is_cancelled() {
        let _ = write_json_error(&mut stream, 401, "cancelled", "session closed").await;
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/list") => handle_list(&mut stream, &client, &session).await,
        ("POST", "/v1/invoke") => handle_invoke(&mut stream, &client, &session, &req.body).await,
        ("POST", "/v1/notify") => handle_notify(&mut stream, &client, &session, &req.body).await,
        _ => {
            let _ = write_json_error(
                &mut stream,
                404,
                "not_found",
                &format!("unknown bridge route '{} {}'", req.method, req.path),
            )
            .await;
        }
    }
}

async fn acquire_invoke_budget(session: &CallSession) -> std::result::Result<(), &'static str> {
    let wait = {
        let mut bucket = session
            .invoke_limiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bucket.try_acquire()
    };
    let Some(delay) = wait else {
        return Ok(());
    };
    if delay > MAX_RATE_WAIT {
        return Err(
            "too many om-call requests from this process; pause briefly between loop iterations",
        );
    }
    tokio::select! {
        biased;
        () = session.cancel.cancelled() => Err("session cancelled"),
        () = tokio::time::sleep(delay) => {
            let mut bucket = session
                .invoke_limiter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if bucket.try_acquire().is_none() {
                Ok(())
            } else {
                Err("too many om-call requests from this process; pause briefly between loop iterations")
            }
        }
    }
}

async fn handle_list(stream: &mut TcpStream, client: &OMachineClient, session: &CallSession) {
    if let Err(msg) = acquire_invoke_budget(session).await {
        let _ = write_json_error(stream, 429, "rate_limited", msg).await;
        return;
    }
    let resp = match session
        .cancel
        .run_until_cancelled(client.runtime().capabilities_for_bot(&session.bot_id))
        .await
    {
        Some(Ok(list)) => list,
        Some(Err(err)) => {
            let _ = write_json_error(stream, 502, "upstream_error", &err.to_string()).await;
            return;
        }
        None => {
            let _ = write_json_error(stream, 499, "cancelled", "session cancelled").await;
            return;
        }
    };

    let mut group_ifaces: HashMap<&str, Option<&proto::InterfaceContract>> = HashMap::new();
    for entry in &resp.capabilities {
        group_ifaces
            .entry(entry.group.as_str())
            .or_insert(entry.interface.as_ref());
    }
    let aliases = derive_cli_group_aliases(group_ifaces);

    let items: Vec<BridgeCapabilityItem> = resp
        .capabilities
        .into_iter()
        .map(|entry| {
            let (_, raw_name) = decode_capability_name(&entry.name);
            let alias = aliases.get(&entry.group).cloned();
            let command = format_cli_capability_command(alias.as_deref(), raw_name);
            BridgeCapabilityItem {
                raw_name: raw_name.to_owned(),
                name: entry.name,
                group: entry.group,
                alias,
                command,
                surface: entry.surface,
                description: entry.description,
                params_schema: entry.params_schema,
            }
        })
        .collect();

    let body = BridgeListResponse {
        bot_id: resp.bot_id,
        capabilities: items,
    };
    let _ = write_json_ok(stream, &body).await;
}

async fn handle_invoke(
    stream: &mut TcpStream,
    client: &OMachineClient,
    session: &CallSession,
    raw_body: &[u8],
) {
    if let Err(msg) = acquire_invoke_budget(session).await {
        let _ = write_json_error(stream, 429, "rate_limited", msg).await;
        return;
    }
    let mut req: BridgeInvokeRequest = match serde_json::from_slice(raw_body) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = write_json_error(
                stream,
                400,
                "invalid_arguments",
                &format!("invalid invoke request JSON: {err}"),
            )
            .await;
            return;
        }
    };

    if !req.blob_files.is_empty()
        && let Err(err) = inject_blob_files(session, client, &mut req.args, &req.blob_files).await
    {
        let _ = write_json_error(stream, 400, err.code(), &err.to_string()).await;
        return;
    }

    let invoke_req = BotCapabilityInvokeRequest {
        bot_id: session.bot_id.clone(),
        capability: req.capability,
        args: req.args,
    };
    let invoked = match session
        .cancel
        .run_until_cancelled(client.runtime().invoke_bot_capability(&invoke_req))
        .await
    {
        Some(Ok(resp)) => resp,
        Some(Err(err)) => {
            let _ = write_json_error(stream, 502, "upstream_error", &err.to_string()).await;
            return;
        }
        None => {
            let _ = write_json_error(stream, 499, "cancelled", "session cancelled").await;
            return;
        }
    };

    let mut saved_blobs = Vec::new();
    if !invoked.is_error
        && let Some(save_dir) = req
            .save_blobs_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        match save_response_blobs(session, client, save_dir, &invoked.parts).await {
            Ok(saved) => saved_blobs = saved,
            Err(err) => {
                let _ = write_json_error(stream, 400, err.code(), &err.to_string()).await;
                return;
            }
        }
    }

    let body = BridgeInvokeResponse {
        parts: invoked.parts,
        is_error: invoked.is_error,
        saved_blobs,
    };
    let _ = write_json_ok(stream, &body).await;
}

async fn handle_notify(
    stream: &mut TcpStream,
    client: &OMachineClient,
    session: &CallSession,
    raw_body: &[u8],
) {
    let limited = {
        let mut bucket = session
            .notify_limiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bucket.try_acquire().is_some()
    };
    if limited {
        let _ = write_json_error(
            stream,
            429,
            "rate_limited",
            "too many om-call notify alerts from this process; wait a few seconds before notifying again",
        )
        .await;
        return;
    }

    let req: BridgeNotifyRequest = match serde_json::from_slice(raw_body) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = write_json_error(
                stream,
                400,
                "invalid_arguments",
                &format!("invalid notify request JSON: {err}"),
            )
            .await;
            return;
        }
    };

    let trimmed = req.text.trim();
    if trimmed.is_empty() && req.blob_files.is_empty() {
        let _ = write_json_error(
            stream,
            400,
            "invalid_arguments",
            "notify requires non-empty text or at least one --blob-file",
        )
        .await;
        return;
    }
    if trimmed.len() > MAX_NOTIFY_TEXT_BYTES {
        let _ = write_json_error(
            stream,
            400,
            "invalid_arguments",
            &format!("notify text exceeds maximum of {MAX_NOTIFY_TEXT_BYTES} bytes"),
        )
        .await;
        return;
    }

    let parts = match build_notify_parts(session, client, trimmed, &req.blob_files).await {
        Ok(parts) => parts,
        Err((status, code, msg)) => {
            let _ = write_json_error(stream, status, code, &msg).await;
            return;
        }
    };

    let priority = req.priority.unwrap_or(Priority::Normal);
    let talk_req = BotTalkRequest {
        bot_id: session.bot_id.clone(),
        parts,
        priority,
        idempotency_key: None,
    };
    match session
        .cancel
        .run_until_cancelled(client.bots().talk(&talk_req))
        .await
    {
        Some(Ok(_)) => {
            let _ = write_json_ok(stream, &BridgeNotifyResponse { delivered: true }).await;
        }
        Some(Err(err)) => {
            warn!(
                bot_id = %session.bot_id,
                proc_id = %session.proc_id,
                error = %err,
                "om-call notify bot.talk failed"
            );
            let _ = write_json_error(stream, 502, "upstream_error", &err.to_string()).await;
        }
        None => {
            let _ = write_json_error(stream, 499, "cancelled", "session cancelled").await;
        }
    }
}

async fn build_notify_parts(
    session: &CallSession,
    client: &OMachineClient,
    trimmed: &str,
    blob_files: &[String],
) -> std::result::Result<Vec<Part>, (u16, &'static str, String)> {
    let mut parts = Vec::with_capacity(1 + blob_files.len());
    let header_text = if trimmed.is_empty() {
        format!("[background process {}] attachment", session.proc_id)
    } else {
        format!("[background process {}] {trimmed}", session.proc_id)
    };
    parts.push(Part::text(header_text));

    for path in blob_files {
        let pushed = push_blob(
            Arc::clone(&session.dirs),
            client,
            PushBlobRequest {
                path: path.clone(),
                mime: None,
                name: None,
                attach: false,
            },
            u64::try_from(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES).unwrap_or(u64::MAX),
            &session.cancel,
        )
        .await
        .map_err(|err| (400, err.code(), err.to_string()))?;
        let blob_id = BlobId::new(pushed.response.blob_id)
            .map_err(|_| (500, "internal", "invalid blob_id from upload".to_owned()))?;
        parts.push(Part::blob(
            blob_id,
            pushed.response.mime,
            pushed.response.name,
        ));
    }
    Ok(parts)
}

async fn inject_blob_files(
    session: &CallSession,
    client: &OMachineClient,
    args: &mut Value,
    blob_files: &[BridgeBlobFileArg],
) -> Result<()> {
    let Some(map) = args.as_object_mut() else {
        return Err(WorkspaceError::InvalidArgument(
            "args must be a JSON object when using --blob-file".to_owned(),
        ));
    };
    for bf in blob_files {
        let pushed = push_blob(
            Arc::clone(&session.dirs),
            client,
            PushBlobRequest {
                path: bf.path.clone(),
                mime: bf.mime.clone(),
                name: bf.name.clone(),
                attach: false,
            },
            u64::try_from(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES).unwrap_or(u64::MAX),
            &session.cancel,
        )
        .await?;
        let blob_id = Value::String(pushed.response.blob_id);
        let insert_as_array = bf.as_array
            || bf.field == "blobs"
            || matches!(map.get(&bf.field), Some(Value::Array(_)));
        if insert_as_array {
            match map.get_mut(&bf.field) {
                Some(Value::Array(arr)) => arr.push(blob_id),
                _ => {
                    map.insert(bf.field.clone(), Value::Array(vec![blob_id]));
                }
            }
        } else {
            map.insert(bf.field.clone(), blob_id);
        }
    }
    Ok(())
}

async fn save_response_blobs(
    session: &CallSession,
    client: &OMachineClient,
    save_dir: &str,
    parts: &[Part],
) -> Result<Vec<BridgeSavedBlob>> {
    let mut saved = Vec::new();
    let mut used_names: HashSet<String> = HashSet::new();
    let dir_prefix = save_dir.trim_end_matches('/');

    for (idx, part) in parts.iter().enumerate() {
        let Part::Blob { id, mime, name } = part else {
            continue;
        };
        let filename = choose_unique_blob_filename(name.as_deref(), mime, idx + 1, &mut used_names);
        let rel_path = if dir_prefix.is_empty() || dir_prefix == "." {
            filename
        } else {
            format!("{dir_prefix}/{filename}")
        };
        let pulled = pull_blob(
            Arc::clone(&session.dirs),
            client,
            PullBlobRequest {
                blob_id: id.to_string(),
                path: rel_path,
                overwrite: true,
            },
            u64::try_from(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES).unwrap_or(u64::MAX),
            &session.cancel,
        )
        .await?;
        saved.push(BridgeSavedBlob {
            blob_id: id.to_string(),
            mime: mime.clone(),
            name: name.clone(),
            saved_path: pulled.path,
        });
    }
    Ok(saved)
}

fn choose_unique_blob_filename(
    raw_name: Option<&str>,
    mime: &str,
    ordinal: usize,
    used: &mut HashSet<String>,
) -> String {
    let base = raw_name
        .and_then(|n| Path::new(n).file_name())
        .and_then(|s| s.to_str())
        .map(sanitize_filename)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("blob_{ordinal}.{}", ext_for_mime(mime)));
    if used.insert(base.clone()) {
        return base;
    }
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (base.as_str(), None),
    };
    for suffix in 2_usize..=10_000 {
        let candidate = match ext {
            Some(e) => format!("{stem}_{suffix}.{e}"),
            None => format!("{stem}_{suffix}"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    format!("blob_{ordinal}.bin")
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

fn ext_for_mime(mime: &str) -> &'static str {
    let essence = mime.split(';').next().unwrap_or(mime).trim();
    match essence {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/plain" => "txt",
        "text/markdown" => "md",
        _ => "bin",
    }
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> std::result::Result<ParsedHttpRequest, (u16, &'static str, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0_u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err((
                431,
                "headers_too_large",
                "HTTP headers exceed 16 KiB".to_owned(),
            ));
        }
        let n = stream.read(&mut tmp).await.map_err(|err| {
            (
                400,
                "read_error",
                format!("failed to read HTTP request: {err}"),
            )
        })?;
        if n == 0 {
            return Err((
                400,
                "unexpected_eof",
                "connection closed before headers".to_owned(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_text = std::str::from_utf8(&buf[..header_end]).map_err(|_| {
        (
            400,
            "invalid_http",
            "HTTP headers must be valid UTF-8".to_owned(),
        )
    })?;
    let headers = parse_http_header_block(header_text)?;

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(headers.content_length);
    if body_start < buf.len() {
        let available = &buf[body_start..];
        let take = available.len().min(headers.content_length);
        body.extend_from_slice(&available[..take]);
    }
    while body.len() < headers.content_length {
        let remaining = headers.content_length - body.len();
        let mut chunk = vec![0_u8; remaining.min(8192)];
        let n = stream.read(&mut chunk).await.map_err(|err| {
            (
                400,
                "read_error",
                format!("failed to read HTTP body: {err}"),
            )
        })?;
        if n == 0 {
            return Err((
                400,
                "unexpected_eof",
                "connection closed mid-body".to_owned(),
            ));
        }
        body.extend_from_slice(&chunk[..n]);
    }

    Ok(ParsedHttpRequest {
        method: headers.method,
        path: headers.path,
        bearer_token: headers.bearer_token,
        body,
    })
}

struct ParsedHttpHeaders {
    method: String,
    path: String,
    content_length: usize,
    bearer_token: Option<String>,
}

fn parse_http_header_block(
    header_text: &str,
) -> std::result::Result<ParsedHttpHeaders, (u16, &'static str, String)> {
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| (400, "invalid_http", "empty HTTP request line".to_owned()))?;
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts
        .next()
        .ok_or_else(|| (400, "invalid_http", "missing HTTP method".to_owned()))?
        .to_owned();
    let raw_target = req_parts
        .next()
        .ok_or_else(|| (400, "invalid_http", "missing HTTP target".to_owned()))?;
    let path = raw_target
        .split_once('?')
        .map_or(raw_target, |(p, _)| p)
        .to_owned();

    let mut content_length: usize = 0;
    let mut bearer_token: Option<String> = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("content-length") {
            content_length = val.parse::<usize>().map_err(|_| {
                (
                    400,
                    "invalid_http",
                    "invalid Content-Length header".to_owned(),
                )
            })?;
            if content_length > MAX_BODY_BYTES {
                return Err((
                    413,
                    "payload_too_large",
                    "request body exceeds 1 MiB".to_owned(),
                ));
            }
        } else if key.eq_ignore_ascii_case("authorization")
            && let Some(tok) = val
                .strip_prefix("Bearer ")
                .or_else(|| val.strip_prefix("bearer "))
        {
            bearer_token = Some(tok.trim().to_owned());
        }
    }
    Ok(ParsedHttpHeaders {
        method,
        path,
        content_length,
        bearer_token,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_json_ok<T: Serialize>(stream: &mut TcpStream, body: &T) -> std::io::Result<()> {
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| {
        json!({ "code": "internal", "message": "serialize error" })
            .to_string()
            .into_bytes()
    });
    write_http_response(stream, 200, "OK", &payload).await
}

async fn write_json_error(
    stream: &mut TcpStream,
    status: u16,
    code: &str,
    message: &str,
) -> std::io::Result<()> {
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        499 => "Client Closed Request",
        502 => "Bad Gateway",
        _ => "Internal Server Error",
    };
    let payload = serde_json::to_vec(&BridgeErrorBody {
        code: code.to_owned(),
        message: message.to_owned(),
    })
    .unwrap_or_default();
    write_http_response(stream, status, reason, &payload).await
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}
