// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Process-isolated capability bridge backing `om-call` inside sandboxed Bot `exec` processes.
//!
//! - **Unix (`#[cfg(unix)]`)**: per-process `0600` Unix Domain Socket bound inside the process's
//!   `0700` temp directory (falling back to a `0700` `/tmp/omc-<hex>/s` dir when `sun_path` would
//!   exceed OS bounds), verified via kernel `peer_cred().uid()` with zero secrets in child env.
//! - **Windows (`#[cfg(not(unix))]`)**: daemon-local `127.0.0.1:0` TCP listener with an auth-first
//!   64-byte stack-buffered token handshake executed prior to any frame allocation.
//! - **Framing**: compact `[u32 big-endian length][UTF-8 JSON]` frames reused across `List` +
//!   `Invoke` on a single connection, replacing hand-rolled HTTP/1.1.

#[cfg(not(unix))]
use std::collections::HashMap;
use std::collections::{BTreeMap, HashSet};
#[cfg(not(unix))]
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use proto::capability::{InvocationSurface, decode_capability_name, format_cli_capability_command};
use proto::control::{BotCapabilityInvokeRequest, BotTalkRequest};
use proto::event::{Part, Priority};
use proto::{BlobId, BotId, Value};
use rand::Rng as _;
use sdk::{CancelToken, OMachineClient};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::Semaphore;
use tracing::{debug, warn};
#[cfg(not(unix))]
use zeroize::Zeroizing;

use crate::blob_bridge::{PullBlobRequest, PushBlobRequest, pull_blob, push_blob};
use crate::contract::{Result, WorkspaceError};
#[cfg(unix)]
use crate::env::OMACHINE_CALL_SOCKET;
#[cfg(not(unix))]
use crate::env::{OMACHINE_CALL_TOKEN, OMACHINE_CALL_URL};
use crate::path::WorkspaceDirs;

/// Maximum incoming `om-call` request frame size (`1 MiB`).
pub const MAX_REQUEST_FRAME_BYTES: usize = 1024 * 1024;
/// Maximum outgoing `om-call` response frame size (`4 MiB`).
pub const MAX_RESPONSE_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Exact ASCII byte length of a 256-bit hex session token (Windows auth-first TCP handshake).
pub const SESSION_TOKEN_HEX_LEN: usize = 64;

const INITIAL_FRAME_CAP_BYTES: usize = 64 * 1024;
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
const LIST_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_NOTIFY_TEXT_BYTES: usize = 8 * 1024;
const MAX_RATE_WAIT: Duration = Duration::from_millis(500);

#[cfg(unix)]
const MAX_CONCURRENT_UDS_CONNS: usize = 32;
#[cfg(not(unix))]
const MAX_CONCURRENT_TCP_CONNS: usize = 64;

/// Conservative `sockaddr_un.sun_path` usable byte cap (`104` on macOS, `108` on Linux minus margin).
#[cfg(target_os = "macos")]
const MAX_SUN_PATH_BYTES: usize = 100;
#[cfg(all(unix, not(target_os = "macos")))]
const MAX_SUN_PATH_BYTES: usize = 104;

const INVOKE_BUCKET_CAPACITY: f64 = 20.0;
const INVOKE_BUCKET_REFILL_PER_SEC: f64 = 5.0;
const NOTIFY_BUCKET_CAPACITY: f64 = 3.0;
const NOTIFY_BUCKET_REFILL_PER_SEC: f64 = 0.2;

/// Tagged request frame sent from `om-call` to [`CallBridge`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeRequest {
    /// Lists all active capabilities callable by this Bot (uses 5s cache unless `refresh` is set).
    List {
        #[serde(default)]
        refresh: bool,
    },
    /// Invokes one mounted Bot capability with optional workspace blob uploads/downloads.
    Invoke(BridgeInvokeRequest),
    /// Sends a rate-limited notification directly to the owning Bot's inbox.
    Notify(BridgeNotifyRequest),
}

/// Tagged response frame returned by [`CallBridge`] to `om-call`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BridgeResponse {
    /// Capability discovery payload.
    List(BridgeListResponse),
    /// Capability execution payload.
    Invoke(BridgeInvokeResponse),
    /// Notification delivery receipt.
    Notify(BridgeNotifyResponse),
    /// Structured bridge or upstream error.
    Error(BridgeErrorBody),
}

/// Resolved entry returned by `BridgeRequest::List` for `om-call` discovery, `--help`, and dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeCapabilityItem {
    /// Full encoded kernel capability name (e.g. `"ext_embodied_b_minecraft__query"` or `"read_blob"`).
    pub name: String,
    /// Owning capability group name (e.g. `"ext_embodied_b_minecraft"` or `"kernel"`).
    pub group: String,
    /// Collision-free short group alias (`None` for `"kernel"` built-ins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Raw capability name inside its group (e.g. `"query"`).
    pub raw_name: String,
    /// Canonical `om-call` command fragment (e.g. `"minecraft query"` or `"read_blob"`).
    pub command: String,
    /// Exposure surface (`direct` or `cli_only`).
    #[serde(default)]
    pub surface: InvocationSurface,
    /// Concise model-facing capability description.
    pub description: String,
    /// JSON Schema for capability arguments.
    pub params_schema: Value,
}

/// Response body returned by `BridgeRequest::List`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeListResponse {
    /// Target Bot owning this session.
    pub bot_id: BotId,
    /// All active capabilities callable through `om-call`.
    pub capabilities: Vec<BridgeCapabilityItem>,
}

/// Workspace file upload directive attached to `BridgeRequest::Invoke` (`--blob-file field=path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Workspace file attachment directive for `BridgeRequest::Notify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeNotifyBlobArg {
    /// Workspace-relative or confined absolute file path.
    pub path: String,
    /// Optional explicit MIME type override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Optional filename override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Request body accepted by `BridgeRequest::Invoke`.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Response body returned by `BridgeRequest::Invoke`.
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

/// Request body accepted by `BridgeRequest::Notify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeNotifyRequest {
    /// Alert text delivered to the owning Bot's inbox.
    #[serde(default)]
    pub text: String,
    /// Optional delivery priority (`low`, `normal`, `high`, `urgent`; default `normal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// Optional confined workspace files uploaded and attached as blobs.
    #[serde(default)]
    pub blob_files: Vec<BridgeNotifyBlobArg>,
}

/// Response body returned by `BridgeRequest::Notify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeNotifyResponse {
    /// `true` once accepted by the kernel inbox.
    pub delivered: bool,
}

/// Structured bridge error envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeErrorBody {
    /// Machine-readable error code.
    pub code: String,
    /// Actionable error diagnostic.
    pub message: String,
}

/// Writes one `[u32 BE length][payload]` frame synchronously (used by `om-call` and tests).
pub fn write_frame_sync<W: Write>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Reads one `[u32 BE length][payload]` frame synchronously with strict `max_bytes` enforcement.
pub fn read_frame_sync<R: Read>(reader: &mut R, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let mut len_buf = [0_u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(usize::MAX);
    if len == 0 || len > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame length {len} outside 1..={max_bytes}"),
        ));
    }
    let mut out = Vec::with_capacity(len.min(INITIAL_FRAME_CAP_BYTES));
    let n = reader.take(len as u64).read_to_end(&mut out)?;
    if n != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "truncated bridge frame",
        ));
    }
    Ok(out)
}

/// Writes one `[u32 BE length][payload]` frame asynchronously.
pub async fn write_frame_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

/// Reads one `[u32 BE length][payload]` frame asynchronously, returning `Ok(None)` on clean EOF
/// between frames and bounding heap allocation prior to reading.
pub async fn read_frame_async<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0_u8; 4];
    let first = reader.read(&mut len_buf[..1]).await?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut len_buf[1..]).await?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(usize::MAX);
    if len == 0 || len > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame length {len} outside 1..={max_bytes}"),
        ));
    }
    let mut out = Vec::with_capacity(len.min(INITIAL_FRAME_CAP_BYTES));
    let n = reader.take(len as u64).read_to_end(&mut out).await?;
    if n != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "truncated bridge frame",
        ));
    }
    Ok(Some(out))
}

/// Reads and verifies the fixed 64-byte ASCII hex auth prefix on the stack before any frame length
/// or heap buffer is read (used on Windows loopback TCP and cross-platform unit tests).
pub async fn read_stack_auth_token<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> std::result::Result<String, BridgeErrorBody> {
    let mut token_buf = [0_u8; SESSION_TOKEN_HEX_LEN];
    tokio::time::timeout(REQUEST_READ_TIMEOUT, reader.read_exact(&mut token_buf))
        .await
        .map_err(|_| BridgeErrorBody {
            code: "timeout".to_owned(),
            message: "auth handshake timed out".to_owned(),
        })?
        .map_err(|_| BridgeErrorBody {
            code: "unauthorized".to_owned(),
            message: "incomplete om-call auth handshake".to_owned(),
        })?;
    if !token_buf.iter().all(u8::is_ascii_hexdigit) {
        return Err(BridgeErrorBody {
            code: "unauthorized".to_owned(),
            message: "malformed om-call session token".to_owned(),
        });
    }
    String::from_utf8(token_buf.to_vec()).map_err(|_| BridgeErrorBody {
        code: "unauthorized".to_owned(),
        message: "malformed om-call session token".to_owned(),
    })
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

/// Materializes `<bin_dir>/om-call` inside a private `0700` helper directory using atomic
/// temp-symlink/temp-copy rename so concurrent `exec` launches never observe transient `ENOENT`.
pub fn materialize_om_call_bin(bin_dir: &Path, source_exe: &Path) -> Result<MaterializedCallBin> {
    if !source_exe.is_file() {
        return Err(WorkspaceError::InvalidArgument(format!(
            "om-call source executable '{}' does not exist",
            source_exe.display()
        )));
    }
    ensure_private_dir(bin_dir)?;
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
    if !must_copy && try_atomic_symlink_unix(&canonical_src, &bin_path) {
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

/// Creates `dir` and restricts Unix permissions to `0o700`.
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
fn try_atomic_symlink_unix(target: &Path, link_path: &Path) -> bool {
    if let Ok(existing) = std::fs::read_link(link_path)
        && existing == target
    {
        return true;
    }
    let Some(parent) = link_path.parent() else {
        return false;
    };
    let tmp = parent.join(format!(
        ".om-call.link.{}.{:08x}",
        std::process::id(),
        random_u32()
    ));
    if std::os::unix::fs::symlink(target, &tmp).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, link_path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

#[cfg(not(unix))]
fn try_atomic_symlink_unix(_target: &Path, _link_path: &Path) -> bool {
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
    let tmp = dest.with_extension(format!("tmp.{}.{:08x}", std::process::id(), random_u32()));
    if let Err(err) = std::fs::copy(source, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = set_executable_permissions(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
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

fn random_u32() -> u32 {
    let mut bytes = [0_u8; 4];
    rand::rng().fill_bytes(&mut bytes);
    u32::from_be_bytes(bytes)
}

fn random_u64() -> u64 {
    let mut bytes = [0_u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    u64::from_be_bytes(bytes)
}

#[cfg(not(unix))]
fn generate_session_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(SESSION_TOKEN_HEX_LEN);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    hex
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
    max_blob_transfer_bytes: Arc<AtomicU64>,
    invoke_limiter: Mutex<TokenBucket>,
    notify_limiter: Mutex<TokenBucket>,
    cached_list: tokio::sync::Mutex<Option<(Instant, BridgeListResponse)>>,
}

impl CallSession {
    fn new(
        bot_id: BotId,
        dirs: Arc<WorkspaceDirs>,
        proc_id: String,
        cancel: CancelToken,
        max_blob_transfer_bytes: Arc<AtomicU64>,
    ) -> Self {
        Self {
            bot_id,
            dirs,
            proc_id,
            cancel,
            max_blob_transfer_bytes,
            invoke_limiter: Mutex::new(TokenBucket::new(
                INVOKE_BUCKET_CAPACITY,
                INVOKE_BUCKET_REFILL_PER_SEC,
            )),
            notify_limiter: Mutex::new(TokenBucket::new(
                NOTIFY_BUCKET_CAPACITY,
                NOTIFY_BUCKET_REFILL_PER_SEC,
            )),
            cached_list: tokio::sync::Mutex::new(None),
        }
    }

    fn effective_max_blob_bytes(&self) -> u64 {
        let configured = self.max_blob_transfer_bytes.load(Ordering::Acquire);
        if configured > 0 {
            configured
        } else {
            u64::try_from(proto::DEFAULT_MAX_BLOB_UPLOAD_BYTES).unwrap_or(u64::MAX)
        }
    }
}

#[cfg(not(unix))]
#[derive(Default)]
struct CallSessionRegistry {
    sessions: Mutex<HashMap<String, Arc<CallSession>>>,
}

#[cfg(not(unix))]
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

/// RAII handle binding one child process's isolated `om-call` transport to its lifetime.
///
/// Dropping this lease immediately revokes access, removes any per-process socket file, and
/// cancels all in-flight capability calls spawned by that process tree.
pub struct CallSessionLease {
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(unix)]
    fallback_dir: Option<PathBuf>,
    #[cfg(unix)]
    cancel: CancelToken,
    #[cfg(not(unix))]
    addr: String,
    #[cfg(not(unix))]
    token: Zeroizing<String>,
    #[cfg(not(unix))]
    registry: Arc<CallSessionRegistry>,
}

impl CallSessionLease {
    /// Injects the platform-native `om-call` transport variables into a spawned child's environment.
    pub fn inject_env(&self, env: &mut BTreeMap<String, String>) {
        #[cfg(unix)]
        {
            env.insert(
                OMACHINE_CALL_SOCKET.to_owned(),
                self.socket_path.to_string_lossy().into_owned(),
            );
        }
        #[cfg(not(unix))]
        {
            env.insert(OMACHINE_CALL_URL.to_owned(), self.addr.clone());
            env.insert(
                OMACHINE_CALL_TOKEN.to_owned(),
                self.token.as_str().to_owned(),
            );
        }
    }
}

impl Drop for CallSessionLease {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            self.cancel.cancel();
            let _ = std::fs::remove_file(&self.socket_path);
            if let Some(ref dir) = self.fallback_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        #[cfg(not(unix))]
        {
            self.registry.revoke(&self.token);
        }
    }
}

impl std::fmt::Debug for CallSessionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(unix)]
        {
            f.debug_struct("CallSessionLease")
                .field("socket_path", &self.socket_path)
                .finish_non_exhaustive()
        }
        #[cfg(not(unix))]
        {
            f.debug_struct("CallSessionLease")
                .field("addr", &self.addr)
                .field("token", &"[REDACTED]")
                .finish_non_exhaustive()
        }
    }
}

/// Process-isolated bridge serving `om-call` invocations for Bot `exec` children.
pub struct CallBridge {
    #[cfg(unix)]
    client: OMachineClient,
    #[cfg(not(unix))]
    addr: String,
    #[cfg(not(unix))]
    registry: Arc<CallSessionRegistry>,
    max_blob_transfer_bytes: Arc<AtomicU64>,
    shutdown: CancelToken,
}

impl std::fmt::Debug for CallBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(unix)]
        {
            f.debug_struct("CallBridge")
                .field("transport", &"unix_domain_socket")
                .finish_non_exhaustive()
        }
        #[cfg(not(unix))]
        {
            f.debug_struct("CallBridge")
                .field("transport", &"loopback_tcp")
                .field("addr", &self.addr)
                .finish_non_exhaustive()
        }
    }
}

impl CallBridge {
    /// Initializes the `om-call` bridge (`per-process UDS` on Unix, `127.0.0.1:0` on Windows).
    pub fn start(client: OMachineClient, max_blob_transfer_bytes: u64) -> Result<Arc<Self>> {
        let max_blob = Arc::new(AtomicU64::new(max_blob_transfer_bytes));
        let shutdown = CancelToken::new();

        #[cfg(unix)]
        {
            Ok(Arc::new(Self {
                client,
                max_blob_transfer_bytes: max_blob,
                shutdown,
            }))
        }

        #[cfg(not(unix))]
        {
            use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
            use tokio::net::TcpListener;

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
                WorkspaceError::Process(format!(
                    "failed to set om-call listener nonblocking: {err}"
                ))
            })?;
            let listener = TcpListener::from_std(std_listener).map_err(|err| {
                WorkspaceError::Process(format!("failed to adopt om-call tokio listener: {err}"))
            })?;

            let registry = Arc::new(CallSessionRegistry::default());
            let bridge = Arc::new(Self {
                addr: local_addr.to_string(),
                registry: Arc::clone(&registry),
                max_blob_transfer_bytes: max_blob,
                shutdown: shutdown.clone(),
            });
            tokio::spawn(run_windows_tcp_accept_loop(
                listener, client, registry, shutdown,
            ));
            Ok(bridge)
        }
    }

    /// Hot-updates the per-blob upload/download ceiling enforced for `--blob-file` and `--save-blobs`.
    pub fn set_max_blob_transfer_bytes(&self, limit: u64) {
        self.max_blob_transfer_bytes.store(limit, Ordering::Release);
    }

    /// Mints an isolated per-process transport scoped strictly to `(bot_id, dirs, proc_id)`.
    pub fn mint_session(
        &self,
        bot_id: BotId,
        dirs: Arc<WorkspaceDirs>,
        proc_id: String,
        temp_dir: &Path,
    ) -> Result<CallSessionLease> {
        let cancel = self.shutdown.child();
        let session = Arc::new(CallSession::new(
            bot_id,
            dirs,
            proc_id,
            cancel.clone(),
            Arc::clone(&self.max_blob_transfer_bytes),
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            use tokio::net::UnixListener;

            let target = choose_unix_socket_path(temp_dir)?;
            let bind_path = target.bind_path();
            if let Some(parent) = bind_path.parent() {
                ensure_private_dir(parent)?;
            }
            let _ = std::fs::remove_file(&bind_path);
            let listener = UnixListener::bind(&bind_path).map_err(|err| {
                target.cleanup_staging();
                WorkspaceError::Process(format!(
                    "failed to bind per-process om-call socket '{}': {err}",
                    bind_path.display()
                ))
            })?;
            if let Err(err) =
                std::fs::set_permissions(&bind_path, std::fs::Permissions::from_mode(0o600))
            {
                let _ = std::fs::remove_file(&bind_path);
                target.cleanup_staging();
                return Err(err.into());
            }
            let expected_uid = std::fs::metadata(&bind_path)?.uid();
            let (socket_path, fallback_dir) = target.publish()?;
            tokio::spawn(run_unix_session_loop(
                listener,
                self.client.clone(),
                session,
                expected_uid,
            ));
            Ok(CallSessionLease {
                socket_path,
                fallback_dir,
                cancel,
            })
        }

        #[cfg(not(unix))]
        {
            let _ = temp_dir;
            let token = generate_session_token();
            self.registry.insert(token.clone(), session);
            Ok(CallSessionLease {
                addr: self.addr.clone(),
                token: Zeroizing::new(token),
                registry: Arc::clone(&self.registry),
            })
        }
    }

    /// Cancels all active sessions and stops accepting new bridge connections.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
        #[cfg(not(unix))]
        self.registry.revoke_all();
    }
}

impl Drop for CallBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(unix)]
enum UnixSocketTarget {
    Direct(PathBuf),
    StagedFallback {
        staging_dir: PathBuf,
        final_dir: PathBuf,
    },
}

#[cfg(unix)]
impl UnixSocketTarget {
    fn bind_path(&self) -> PathBuf {
        match self {
            Self::Direct(path) => path.clone(),
            Self::StagedFallback { staging_dir, .. } => staging_dir.join("s"),
        }
    }

    fn cleanup_staging(&self) {
        if let Self::StagedFallback { staging_dir, .. } = self {
            let _ = std::fs::remove_dir_all(staging_dir);
        }
    }

    /// Atomically publishes a bound, listening, `0600` fallback socket under `/tmp/omc-<hex>/s`
    /// so concurrent stale-socket sweeps can never observe an unbound or pre-`listen()` directory.
    fn publish(self) -> Result<(PathBuf, Option<PathBuf>)> {
        match self {
            Self::Direct(path) => Ok((path, None)),
            Self::StagedFallback {
                staging_dir,
                final_dir,
            } => {
                if let Err(err) = std::fs::rename(&staging_dir, &final_dir) {
                    let _ = std::fs::remove_dir_all(&staging_dir);
                    return Err(WorkspaceError::Process(format!(
                        "failed to publish per-process om-call socket dir '{}': {err}",
                        final_dir.display()
                    )));
                }
                Ok((final_dir.join("s"), Some(final_dir)))
            }
        }
    }
}

#[cfg(unix)]
fn choose_unix_socket_path(temp_dir: &Path) -> Result<UnixSocketTarget> {
    let primary = temp_dir.join(format!(".om-{:08x}.s", random_u32()));
    if primary.as_os_str().len() <= MAX_SUN_PATH_BYTES {
        return Ok(UnixSocketTarget::Direct(primary));
    }
    let nonce = random_u64();
    let staging_dir = PathBuf::from(format!("/tmp/.omc-init-{nonce:016x}"));
    let final_dir = PathBuf::from(format!("/tmp/omc-{nonce:016x}"));
    ensure_private_dir(&staging_dir)?;
    Ok(UnixSocketTarget::StagedFallback {
        staging_dir,
        final_dir,
    })
}

#[cfg(unix)]
async fn run_unix_session_loop(
    listener: tokio::net::UnixListener,
    client: OMachineClient,
    session: Arc<CallSession>,
    expected_uid: u32,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_UDS_CONNS));
    loop {
        let permit = tokio::select! {
            biased;
            () = session.cancel.cancelled() => break,
            res = Arc::clone(&sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            },
        };
        let accepted = tokio::select! {
            biased;
            () = session.cancel.cancelled() => break,
            res = listener.accept() => res,
        };
        let (mut stream, _) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                drop(permit);
                debug!(error = %err, "om-call UDS accept error");
                tokio::select! {
                    biased;
                    () = session.cancel.cancelled() => break,
                    () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                }
                continue;
            }
        };
        let uid_ok = stream
            .peer_cred()
            .is_ok_and(|cred| cred.uid() == expected_uid);
        if !uid_ok {
            warn!("rejected om-call UDS connection from mismatched peer uid");
            drop(permit);
            continue;
        }
        let client_clone = client.clone();
        let session_clone = Arc::clone(&session);
        tokio::spawn(async move {
            let _permit = permit;
            serve_framed_connection(&mut stream, &client_clone, &session_clone).await;
        });
    }
}

#[cfg(not(unix))]
async fn run_windows_tcp_accept_loop(
    listener: tokio::net::TcpListener,
    client: OMachineClient,
    registry: Arc<CallSessionRegistry>,
    shutdown: CancelToken,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TCP_CONNS));
    loop {
        let permit = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = Arc::clone(&sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            },
        };
        let accepted = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            res = listener.accept() => res,
        };
        let (mut stream, _) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                drop(permit);
                debug!(error = %err, "om-call TCP accept error");
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                }
                continue;
            }
        };
        let client_clone = client.clone();
        let reg_clone = Arc::clone(&registry);
        tokio::spawn(async move {
            let _permit = permit;
            let token = match read_stack_auth_token(&mut stream).await {
                Ok(t) => t,
                Err(err) => {
                    let _ = send_bridge_response(&mut stream, &BridgeResponse::Error(err)).await;
                    return;
                }
            };
            let Some(session) = reg_clone.get(&token) else {
                let _ = send_bridge_response(
                    &mut stream,
                    &BridgeResponse::Error(BridgeErrorBody {
                        code: "unauthorized".to_owned(),
                        message: "invalid or expired om-call session token".to_owned(),
                    }),
                )
                .await;
                return;
            };
            serve_framed_connection(&mut stream, &client_clone, &session).await;
        });
    }
}

async fn serve_framed_connection<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    client: &OMachineClient,
    session: &CallSession,
) {
    loop {
        if session.cancel.is_cancelled() {
            let _ = send_bridge_response(
                stream,
                &BridgeResponse::Error(BridgeErrorBody {
                    code: "cancelled".to_owned(),
                    message: "session closed".to_owned(),
                }),
            )
            .await;
            return;
        }
        let read_res = tokio::select! {
            biased;
            () = session.cancel.cancelled() => return,
            res = tokio::time::timeout(
                REQUEST_READ_TIMEOUT,
                read_frame_async(stream, MAX_REQUEST_FRAME_BYTES),
            ) => res,
        };
        let raw = match read_res {
            Ok(Ok(Some(bytes))) => bytes,
            Ok(Ok(None)) => return,
            Ok(Err(err)) => {
                let _ = send_bridge_response(
                    stream,
                    &BridgeResponse::Error(BridgeErrorBody {
                        code: "invalid_arguments".to_owned(),
                        message: format!("invalid bridge request frame: {err}"),
                    }),
                )
                .await;
                return;
            }
            Err(_) => {
                let _ = send_bridge_response(
                    stream,
                    &BridgeResponse::Error(BridgeErrorBody {
                        code: "timeout".to_owned(),
                        message: "bridge request frame timed out".to_owned(),
                    }),
                )
                .await;
                return;
            }
        };

        let request: BridgeRequest = match serde_json::from_slice(&raw) {
            Ok(req) => req,
            Err(err) => {
                let _ = send_bridge_response(
                    stream,
                    &BridgeResponse::Error(BridgeErrorBody {
                        code: "invalid_arguments".to_owned(),
                        message: format!("invalid bridge request JSON: {err}"),
                    }),
                )
                .await;
                return;
            }
        };

        let response = match request {
            BridgeRequest::List { refresh } => handle_list(client, session, refresh).await,
            BridgeRequest::Invoke(req) => handle_invoke(client, session, req).await,
            BridgeRequest::Notify(req) => handle_notify(client, session, req).await,
        };
        if send_bridge_response(stream, &response).await.is_err() {
            return;
        }
    }
}

async fn send_bridge_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &BridgeResponse,
) -> std::io::Result<()> {
    let encoded = serde_json::to_vec(resp).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("encode bridge response: {err}"),
        )
    })?;
    if encoded.len() > MAX_RESPONSE_FRAME_BYTES {
        let fallback = serde_json::to_vec(&BridgeResponse::Error(BridgeErrorBody {
            code: "limit_exceeded".to_owned(),
            message: format!(
                "bridge response ({} bytes) exceeded maximum frame size ({MAX_RESPONSE_FRAME_BYTES} bytes)",
                encoded.len()
            ),
        }))
        .unwrap_or_default();
        return write_frame_async(writer, &fallback).await;
    }
    write_frame_async(writer, &encoded).await
}

fn bridge_err(code: &str, message: impl Into<String>) -> BridgeResponse {
    BridgeResponse::Error(BridgeErrorBody {
        code: code.to_owned(),
        message: message.into(),
    })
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

async fn handle_list(
    client: &OMachineClient,
    session: &CallSession,
    refresh: bool,
) -> BridgeResponse {
    if !refresh {
        let guard = session.cached_list.lock().await;
        if let Some((fetched_at, cached)) = guard.as_ref()
            && fetched_at.elapsed() < LIST_CACHE_TTL
        {
            return BridgeResponse::List(cached.clone());
        }
    }

    let resp = match session
        .cancel
        .run_until_cancelled(client.runtime().capabilities_for_bot(&session.bot_id))
        .await
    {
        Some(Ok(list)) => list,
        Some(Err(err)) => return bridge_err("upstream_error", err.to_string()),
        None => return bridge_err("cancelled", "session cancelled"),
    };

    let items: Vec<BridgeCapabilityItem> = resp
        .capabilities
        .into_iter()
        .map(|entry| {
            let (_, raw_name) = decode_capability_name(&entry.name);
            let command = format_cli_capability_command(entry.alias.as_deref(), raw_name);
            BridgeCapabilityItem {
                raw_name: raw_name.to_owned(),
                name: entry.name,
                group: entry.group,
                alias: entry.alias,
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
    *session.cached_list.lock().await = Some((Instant::now(), body.clone()));
    BridgeResponse::List(body)
}

async fn handle_invoke(
    client: &OMachineClient,
    session: &CallSession,
    mut req: BridgeInvokeRequest,
) -> BridgeResponse {
    if let Err(msg) = acquire_invoke_budget(session).await {
        return bridge_err("rate_limited", msg);
    }

    // Pre-validate `--save-blobs` destination strictly inside WorkspaceDirs BEFORE invoking the
    // upstream capability so `/`, `/etc`, or `../escape` fail closed immediately.
    let validated_save_dir = match req
        .save_blobs_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw_dir) => match session.dirs.resolve_target(raw_dir, true) {
            Ok((_, _, display_dir)) => Some(display_dir),
            Err(err) => return bridge_err(err.code(), err.to_string()),
        },
        None => None,
    };

    if !req.blob_files.is_empty()
        && let Err(err) = inject_blob_files(session, client, &mut req.args, &req.blob_files).await
    {
        return bridge_err(err.code(), err.to_string());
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
        Some(Err(err)) => return bridge_err("upstream_error", err.to_string()),
        None => return bridge_err("cancelled", "session cancelled"),
    };

    let mut saved_blobs = Vec::new();
    if !invoked.is_error
        && let Some(save_dir) = validated_save_dir.as_deref()
    {
        match save_response_blobs(session, client, save_dir, &invoked.parts).await {
            Ok(saved) => saved_blobs = saved,
            Err(err) => return bridge_err(err.code(), err.to_string()),
        }
    }

    BridgeResponse::Invoke(BridgeInvokeResponse {
        parts: invoked.parts,
        is_error: invoked.is_error,
        saved_blobs,
    })
}

async fn handle_notify(
    client: &OMachineClient,
    session: &CallSession,
    req: BridgeNotifyRequest,
) -> BridgeResponse {
    let limited = {
        let mut bucket = session
            .notify_limiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bucket.try_acquire().is_some()
    };
    if limited {
        return bridge_err(
            "rate_limited",
            "too many om-call notify alerts from this process; wait a few seconds before notifying again",
        );
    }

    let trimmed = req.text.trim();
    if trimmed.is_empty() && req.blob_files.is_empty() {
        return bridge_err(
            "invalid_arguments",
            "notify requires non-empty text or at least one --blob-file",
        );
    }
    if trimmed.len() > MAX_NOTIFY_TEXT_BYTES {
        return bridge_err(
            "invalid_arguments",
            format!("notify text exceeds maximum of {MAX_NOTIFY_TEXT_BYTES} bytes"),
        );
    }

    let parts = match build_notify_parts(session, client, trimmed, &req.blob_files).await {
        Ok(parts) => parts,
        Err((code, msg)) => return bridge_err(code, msg),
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
        Some(Ok(_)) => BridgeResponse::Notify(BridgeNotifyResponse { delivered: true }),
        Some(Err(err)) => {
            warn!(
                bot_id = %session.bot_id,
                proc_id = %session.proc_id,
                error = %err,
                "om-call notify bot.talk failed"
            );
            bridge_err("upstream_error", err.to_string())
        }
        None => bridge_err("cancelled", "session cancelled"),
    }
}

async fn build_notify_parts(
    session: &CallSession,
    client: &OMachineClient,
    trimmed: &str,
    blob_files: &[BridgeNotifyBlobArg],
) -> std::result::Result<Vec<Part>, (&'static str, String)> {
    let mut parts = Vec::with_capacity(1 + blob_files.len());
    let header_text = if trimmed.is_empty() {
        format!("[background process {}] attachment", session.proc_id)
    } else {
        format!("[background process {}] {trimmed}", session.proc_id)
    };
    parts.push(Part::text(header_text));

    let max_bytes = session.effective_max_blob_bytes();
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
            max_bytes,
            &session.cancel,
        )
        .await
        .map_err(|err| (err.code(), err.to_string()))?;
        let blob_id = BlobId::new(pushed.response.blob_id)
            .map_err(|_| ("internal", "invalid blob_id from upload".to_owned()))?;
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
    let max_bytes = session.effective_max_blob_bytes();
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
            max_bytes,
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
    validated_save_dir: &str,
    parts: &[Part],
) -> Result<Vec<BridgeSavedBlob>> {
    let mut saved = Vec::new();
    let mut used_names: HashSet<String> = HashSet::new();
    let dir_prefix = validated_save_dir.trim_end_matches('/');
    let max_bytes = session.effective_max_blob_bytes();

    for (idx, part) in parts.iter().enumerate() {
        let Part::Blob { id, mime, name } = part else {
            continue;
        };
        let filename = choose_unique_blob_filename(name.as_deref(), mime, idx + 1, &mut used_names);
        let rel_path = if validated_save_dir == "." {
            filename
        } else if dir_prefix.is_empty() {
            format!("/{filename}")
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
            max_bytes,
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
    let essence = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "text/csv" => "csv",
        "text/html" => "html",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "application/zip" => "zip",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-tar" => "tar",
        _ => "bin",
    }
}
