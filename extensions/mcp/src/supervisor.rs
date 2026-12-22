// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-server asynchronous supervisor actor managing `stdio` process-group isolation, Streamable
//! HTTP + reactive OAuth 2.1 transport, anti-rug-pull manifest pinning, debounced
//! `tools/list_changed` refreshes, jittered reconnect backoff, KV-cache anti-flapping, and
//! atomic `CapabilitiesSync` publishing over `WS /v1/extension`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use host::process::{compute_jittered_backoff, spawn_bounded_pipe_drain};
use http::{HeaderName, HeaderValue};
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use proto::SourceId;
use proto::capability::{CapabilityGroup, CapabilitySpec, encode_remote_capability_name};
use proto::skill::RemoteSkillSpec;
use rmcp::ServiceError;
use rmcp::model::{ProtocolVersion, Tool};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, Peer, QuitReason, RoleClient, RunningService,
    RunningServiceCancellationToken, serve_client_with_lifecycle,
};
use rmcp::transport::TokioChildProcess;
use rmcp::transport::auth::AuthClient;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::bridge::{
    MAX_RECENT_LOGS, McpClientHandler, McpLiveSlot, McpToolRuntime, ProgressHeartbeats,
    RuntimeAuthEvent,
};
use crate::config::McpRuntimeConfig;
use crate::contract::{
    MAX_CLAIM_BYTES, MAX_INSTRUCTIONS_BYTES, MCP_STATE_PREFIX, McpError, McpLogEntry, McpPinPolicy,
    McpPinStatus, McpServerDetail, McpServerSpec, McpServerState, McpServerSummary,
    McpSkillMountStatus, McpSkillSummary, McpToolSummary, McpTransportSpec, Result,
    SIGNAL_CATALOG_CHANGED, SIGNAL_SERVER_STATE_CHANGED,
};
use crate::host_port::GatewayMcpHostPort;
use crate::oauth::{CachedAuthChallenge, build_auth_manager, restore_stored_oauth_credentials};
use crate::schema::{
    ToolManifestEntry, compute_group_snapshot_sha256, compute_manifest_sha256,
    compute_skills_snapshot_sha256, normalize_mcp_input_schema, resolve_mcp_tool_effect,
    sanitize_mcp_tool_name,
};
use crate::skills::{
    VerifiedSkillBlobCache, materialize_server_skills, plan_server_skills, summaries_blocked_by_pin,
};
use crate::vault::{McpEnvSnapshot, McpSecretVault};

const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const TOOLS_CHANGED_DEBOUNCE: Duration = Duration::from_millis(500);
const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 60_000;
const HEALTHY_SESSION_RESET: Duration = Duration::from_secs(30);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HTTP_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTTP_ERROR_BYTES: usize = 64 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 256;

/// Persistent record written atomically into host `StateStore` at relative `"server:<name>"`
/// (transparently scoped by the server to `"ext:mcp:server:<name>"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredServerRecord {
    pub(crate) spec: McpServerSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pinned_manifest_sha256: Option<String>,
}

/// Active mounted tool set for a single MCP server, synchronized atomically via `CapabilitiesSync`.
pub(crate) struct MountedMcpGroup {
    pub(crate) group: CapabilityGroup,
    pub(crate) tools: HashMap<String, Arc<McpToolRuntime>>,
}

/// Process-local registry aggregating every live MCP server's mounted [`CapabilityGroup`] and
/// synchronizing the merged list atomically over `WS /v1/extension`.
#[derive(Default)]
pub(crate) struct MountedGroupRegistry {
    groups: RwLock<BTreeMap<String, MountedMcpGroup>>,
    sync_lock: Mutex<()>,
}

impl MountedGroupRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn upsert(
        &self,
        server_name: String,
        mounted: MountedMcpGroup,
        host: &GatewayMcpHostPort,
    ) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let snapshot = {
            let mut map = self
                .groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(server_name, mounted);
            map.values().map(|m| m.group.clone()).collect()
        };
        host.sync_capability_groups(snapshot).await
    }

    pub(crate) async fn remove(&self, server_name: &str, host: &GatewayMcpHostPort) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let snapshot = {
            let mut map = self
                .groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.remove(server_name).is_none() {
                return Ok(());
            }
            map.values().map(|m| m.group.clone()).collect()
        };
        host.sync_capability_groups(snapshot).await
    }

    pub(crate) async fn clear_all(&self, host: &GatewayMcpHostPort) {
        let _sync_guard = self.sync_lock.lock().await;
        {
            let mut map = self
                .groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.is_empty() {
                return;
            }
            map.clear();
        }
        let _ = host.sync_capability_groups(Vec::new()).await;
    }

    fn all_capability_groups(&self) -> Vec<CapabilityGroup> {
        self.groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|m| m.group.clone())
            .collect()
    }

    pub(crate) async fn resync_all(&self, host: &GatewayMcpHostPort) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let groups = self.all_capability_groups();
        if groups.is_empty() {
            return Ok(());
        }
        host.sync_capability_groups(groups).await
    }

    pub(crate) fn lookup_tool(&self, group: &str, name: &str) -> Option<Arc<McpToolRuntime>> {
        self.groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(group)
            .and_then(|g| g.tools.get(name))
            .cloned()
    }
}

/// Process-local registry aggregating every live MCP server's mounted SEP-2640 [`RemoteSkillSpec`]
/// entries and synchronizing the merged list atomically over `WS /v1/extension` (`SkillsSync`).
#[derive(Default)]
pub(crate) struct MountedSkillRegistry {
    by_server: RwLock<BTreeMap<String, Vec<RemoteSkillSpec>>>,
    sync_lock: Mutex<()>,
}

impl MountedSkillRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn upsert(
        &self,
        server_name: String,
        skills: Vec<RemoteSkillSpec>,
        host: &GatewayMcpHostPort,
    ) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let merged = {
            let mut map = self
                .by_server
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if skills.is_empty() {
                if map.remove(&server_name).is_none() {
                    return Ok(());
                }
            } else {
                map.insert(server_name, skills);
            }
            merge_server_skills(&map)
        };
        host.sync_skills(merged).await
    }

    pub(crate) async fn remove(&self, server_name: &str, host: &GatewayMcpHostPort) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let merged = {
            let mut map = self
                .by_server
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.remove(server_name).is_none() {
                return Ok(());
            }
            merge_server_skills(&map)
        };
        host.sync_skills(merged).await
    }

    pub(crate) async fn clear_all(&self, host: &GatewayMcpHostPort) {
        let _sync_guard = self.sync_lock.lock().await;
        {
            let mut map = self
                .by_server
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if map.is_empty() {
                return;
            }
            map.clear();
        }
        let _ = host.sync_skills(Vec::new()).await;
    }

    fn all_skills(&self) -> Vec<RemoteSkillSpec> {
        let map = self
            .by_server
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        merge_server_skills(&map)
    }

    pub(crate) async fn resync_all(&self, host: &GatewayMcpHostPort) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let skills = self.all_skills();
        if skills.is_empty() {
            return Ok(());
        }
        host.sync_skills(skills).await
    }
}

fn merge_server_skills(by_server: &BTreeMap<String, Vec<RemoteSkillSpec>>) -> Vec<RemoteSkillSpec> {
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut merged = Vec::new();
    for (server_name, skills) in by_server {
        for skill in skills {
            if let Some(winner) = seen.get(&skill.name) {
                warn!(
                    server = %server_name,
                    winner = %winner,
                    skill = %skill.name,
                    "skipping duplicate MCP skill name already mounted by another MCP server"
                );
                continue;
            }
            seen.insert(skill.name.clone(), server_name.clone());
            merged.push(skill.clone());
        }
    }
    merged.sort_by(|a, b| a.name.cmp(&b.name));
    merged
}

/// Shared point-in-time operational snapshot updated by the supervisor and read lock-free by RPCs.
pub(crate) struct ServerSnapshot {
    pub(crate) spec: McpServerSpec,
    pub(crate) state: McpServerState,
    pub(crate) pin_status: McpPinStatus,
    pub(crate) pinned_manifest_sha256: Option<String>,
    pub(crate) current_manifest_sha256: Option<String>,
    pub(crate) server_info: Option<String>,
    pub(crate) tools: Vec<McpToolSummary>,
    pub(crate) skills: Vec<McpSkillSummary>,
    pub(crate) connected_since_ms: Option<i64>,
    pub(crate) last_transition_ms: Option<i64>,
    pub(crate) consecutive_failures: u32,
    pub(crate) next_retry_at_ms: Option<i64>,
    pub(crate) last_error: Option<String>,
    pub(crate) cached_auth_challenge: Option<CachedAuthChallenge>,
    pub(crate) stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    pub(crate) recent_logs: Arc<StdMutex<VecDeque<McpLogEntry>>>,
}

impl ServerSnapshot {
    fn new(record: StoredServerRecord, max_stderr_lines: usize, now_ms: i64) -> Self {
        let state = if record.spec.enabled {
            McpServerState::Connecting
        } else {
            McpServerState::Disabled
        };
        let pin_status = if record.pinned_manifest_sha256.is_some()
            && record.spec.pin_policy != McpPinPolicy::Off
        {
            McpPinStatus::Pinned
        } else {
            McpPinStatus::Unpinned
        };
        Self {
            spec: record.spec,
            state,
            pin_status,
            pinned_manifest_sha256: record.pinned_manifest_sha256,
            current_manifest_sha256: None,
            server_info: None,
            tools: Vec::new(),
            skills: Vec::new(),
            connected_since_ms: None,
            last_transition_ms: Some(now_ms),
            consecutive_failures: 0,
            next_retry_at_ms: None,
            last_error: None,
            cached_auth_challenge: None,
            stderr_tail: Arc::new(StdMutex::new(VecDeque::with_capacity(max_stderr_lines))),
            recent_logs: Arc::new(StdMutex::new(VecDeque::with_capacity(MAX_RECENT_LOGS))),
        }
    }

    pub(crate) fn to_summary(&self, has_oauth_tokens: bool) -> McpServerSummary {
        let (transport_kind, target) = match &self.spec.transport {
            McpTransportSpec::Stdio { command, .. } => ("stdio".to_owned(), command.clone()),
            McpTransportSpec::Http { url, .. } => ("http".to_owned(), url.clone()),
        };
        let tools_count = if matches!(self.state, McpServerState::Ready | McpServerState::Degraded)
        {
            self.tools.iter().filter(|t| t.mounted).count()
        } else {
            0
        };
        let filtered_tools_count = self.tools.iter().filter(|t| !t.mounted).count();
        let skills_count = if matches!(self.state, McpServerState::Ready | McpServerState::Degraded)
        {
            self.skills
                .iter()
                .filter(|s| s.status == McpSkillMountStatus::Mounted)
                .count()
        } else {
            0
        };
        McpServerSummary {
            name: self.spec.name.clone(),
            enabled: self.spec.enabled,
            transport_kind,
            target,
            exposure: self.spec.exposure,
            state: self.state,
            tools_count,
            filtered_tools_count,
            skills_count,
            pin_policy: self.spec.pin_policy,
            pin_status: self.pin_status,
            has_oauth_tokens,
            connected_since_ms: self.connected_since_ms,
            last_transition_ms: self.last_transition_ms,
            consecutive_failures: self.consecutive_failures,
            next_retry_at_ms: self.next_retry_at_ms,
            last_error: self.last_error.clone(),
        }
    }

    pub(crate) fn to_detail(
        &self,
        secret_env_keys: Vec<String>,
        secret_header_keys: Vec<String>,
        has_oauth_client_secret: bool,
        has_oauth_tokens: bool,
    ) -> McpServerDetail {
        McpServerDetail {
            spec: self.spec.clone(),
            summary: self.to_summary(has_oauth_tokens),
            secret_env_keys,
            secret_header_keys,
            has_oauth_client_secret,
            current_manifest_sha256: self.current_manifest_sha256.clone(),
            pinned_manifest_sha256: self.pinned_manifest_sha256.clone(),
            server_info: self.server_info.clone(),
            tools: self.tools.clone(),
            skills: self.skills.clone(),
            stderr_tail: self
                .stderr_tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned()
                .collect(),
            recent_logs: self
                .recent_logs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned()
                .collect(),
        }
    }
}

pub(crate) enum SupervisorCommand {
    Reconcile {
        spec: Box<McpServerSpec>,
        ack: Option<oneshot::Sender<McpServerSummary>>,
    },
    SetEnabled {
        enabled: bool,
        ack: oneshot::Sender<Result<McpServerSummary>>,
    },
    Reconnect {
        ack: oneshot::Sender<McpServerSummary>,
    },
    AcceptPin {
        ack: oneshot::Sender<Result<McpServerSummary>>,
    },
    AuthCompleted {
        ack: oneshot::Sender<McpServerSummary>,
    },
    AuthRevoked {
        ack: oneshot::Sender<()>,
    },
    ResyncSkills,
    ConfigUpdated,
    Shutdown,
}

pub(crate) struct ServerHandle {
    pub(crate) snapshot: Arc<RwLock<ServerSnapshot>>,
    pub(crate) cmd_tx: mpsc::UnboundedSender<SupervisorCommand>,
    pub(crate) invalid_grant_tx: mpsc::UnboundedSender<String>,
    pub(crate) shutdown: CancelToken,
    pub(crate) task: JoinHandle<()>,
}

pub(crate) struct SupervisorDeps {
    pub(crate) host: Arc<GatewayMcpHostPort>,
    pub(crate) mounted: Arc<MountedGroupRegistry>,
    pub(crate) mounted_skills: Arc<MountedSkillRegistry>,
    pub(crate) vault: Arc<McpSecretVault>,
    pub(crate) env: Arc<McpEnvSnapshot>,
    pub(crate) workspace_dir: PathBuf,
    pub(crate) runtime_config: Arc<RwLock<McpRuntimeConfig>>,
    pub(crate) handshake_timeout_override: Option<Duration>,
}

pub(crate) fn spawn_server_supervisor(
    record: StoredServerRecord,
    deps: SupervisorDeps,
    initial_ack: Option<oneshot::Sender<McpServerSummary>>,
) -> ServerHandle {
    let max_stderr_lines = deps
        .runtime_config
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .max_stderr_lines;
    let now_ms = deps.host.now_ms();
    let snapshot = Arc::new(RwLock::new(ServerSnapshot::new(
        record.clone(),
        max_stderr_lines,
        now_ms,
    )));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (invalid_grant_tx, invalid_grant_rx) = mpsc::unbounded_channel();
    let (runtime_auth_tx, runtime_auth_rx) = mpsc::unbounded_channel();
    let shutdown = CancelToken::new();

    let actor = ServerActor {
        name: record.spec.name.clone(),
        spec: record.spec,
        pinned_manifest_sha256: record.pinned_manifest_sha256,
        deps,
        snapshot: Arc::clone(&snapshot),
        live_slot: Arc::new(McpLiveSlot::new()),
        progress: Arc::new(ProgressHeartbeats::new()),
        invalid_grant_tx: invalid_grant_tx.clone(),
        runtime_auth_tx,
        current_session_gen: 0,
        shutdown: shutdown.clone(),
        last_group_hash: None,
        last_skills_hash: None,
        verified_skill_blobs: VerifiedSkillBlobCache::default(),
        consecutive_failures: 0,
        active: None,
        catalog_changed_rx: None,
        pending_stderr_task: None,
    };

    let task = tokio::spawn(actor.run(cmd_rx, invalid_grant_rx, runtime_auth_rx, initial_ack));
    ServerHandle {
        snapshot,
        cmd_tx,
        invalid_grant_tx,
        shutdown,
        task,
    }
}

struct ActiveSession {
    peer: Peer<RoleClient>,
    cancel_token: RunningServiceCancellationToken,
    exit_task: JoinHandle<std::result::Result<QuitReason, tokio::task::JoinError>>,
    connected_at: Instant,
}

struct ServerActor {
    name: String,
    spec: McpServerSpec,
    pinned_manifest_sha256: Option<String>,
    deps: SupervisorDeps,
    snapshot: Arc<RwLock<ServerSnapshot>>,
    live_slot: Arc<McpLiveSlot>,
    progress: Arc<ProgressHeartbeats>,
    invalid_grant_tx: mpsc::UnboundedSender<String>,
    runtime_auth_tx: mpsc::UnboundedSender<RuntimeAuthEvent>,
    current_session_gen: u64,
    shutdown: CancelToken,
    last_group_hash: Option<String>,
    last_skills_hash: Option<String>,
    verified_skill_blobs: VerifiedSkillBlobCache,
    consecutive_failures: u32,
    active: Option<ActiveSession>,
    catalog_changed_rx: Option<mpsc::UnboundedReceiver<()>>,
    pending_stderr_task: Option<JoinHandle<()>>,
}

impl ServerActor {
    async fn run(
        mut self,
        mut cmd_rx: mpsc::UnboundedReceiver<SupervisorCommand>,
        mut invalid_grant_rx: mpsc::UnboundedReceiver<String>,
        mut runtime_auth_rx: mpsc::UnboundedReceiver<RuntimeAuthEvent>,
        initial_ack: Option<oneshot::Sender<McpServerSummary>>,
    ) {
        let mut retry_at: Option<Instant> = None;

        if self.spec.enabled {
            retry_at = self.attempt_connect().await;
        } else {
            self.set_state(McpServerState::Disabled, None, None);
        }
        if let Some(ack) = initial_ack {
            let _ = ack.send(self.current_summary().await);
        }

        let mut debounce_deadline: Option<Instant> = None;

        while !self.shutdown.is_cancelled() {
            let sleep_target = earliest_deadline(retry_at, debounce_deadline);
            let timer = async move {
                match sleep_target {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(timer);

            let has_active = self.active.is_some();
            tokio::select! {
                biased;

                () = self.shutdown.cancelled() => {
                    break;
                }

                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    if self.handle_command(cmd, &mut retry_at, &mut debounce_deadline).await {
                        break;
                    }
                }

                Some(_) = invalid_grant_rx.recv() => {
                    warn!(server = %self.name, "OAuth refresh token rejected (invalid_grant); transitioning to needs_auth");
                    self.disconnect_active(true).await;
                    retry_at = None;
                    debounce_deadline = None;
                    self.set_state(
                        McpServerState::NeedsAuth,
                        Some("OAuth refresh token expired or revoked; run `om mcp auth`".to_owned()),
                        None,
                    );
                }

                Some(auth_ev) = runtime_auth_rx.recv() => {
                    self.handle_runtime_auth_event(auth_ev, &mut retry_at, &mut debounce_deadline)
                        .await;
                }

                res = async {
                    if let Some(active) = self.active.as_mut() {
                        Some((&mut active.exit_task).await)
                    } else {
                        std::future::pending().await
                    }
                }, if has_active => {
                    if let Some(exit_res) = res {
                        self.handle_unexpected_exit(&exit_res, &mut retry_at, &mut debounce_deadline).await;
                    }
                }

                notif = async {
                    if let Some(rx) = self.catalog_changed_rx.as_mut() {
                        rx.recv().await
                    } else {
                        std::future::pending().await
                    }
                }, if self.catalog_changed_rx.is_some() => {
                    if notif.is_some() {
                        debounce_deadline = Some(Instant::now() + TOOLS_CHANGED_DEBOUNCE);
                    }
                }

                () = &mut timer, if sleep_target.is_some() => {
                    let now = Instant::now();
                    if let Some(dl) = debounce_deadline && now >= dl {
                        debounce_deadline = None;
                        self.refresh_active_catalog(&mut retry_at, &mut debounce_deadline)
                            .await;
                    }
                    if let Some(rt) = retry_at && now >= rt {
                        retry_at = None;
                        if self.spec.enabled && self.active.is_none() {
                            retry_at = self.attempt_connect().await;
                        }
                    }
                }
            }
        }

        self.disconnect_active(true).await;
    }

    async fn reset_and_reconnect(
        &mut self,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) {
        self.consecutive_failures = 0;
        *retry_at = None;
        *debounce_deadline = None;
        self.disconnect_active(!self.spec.enabled).await;
        if self.spec.enabled {
            *retry_at = self.attempt_connect().await;
        } else {
            self.set_state(McpServerState::Disabled, None, None);
        }
    }

    async fn handle_command(
        &mut self,
        cmd: SupervisorCommand,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) -> bool {
        match cmd {
            SupervisorCommand::Reconcile { spec, ack } => {
                let transport_target_changed = transport_target_key(&self.spec.transport)
                    != transport_target_key(&spec.transport);
                self.spec = *spec;
                {
                    let mut snap = self
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    snap.spec = self.spec.clone();
                    if transport_target_changed {
                        snap.cached_auth_challenge = None;
                    }
                }
                self.reset_and_reconnect(retry_at, debounce_deadline).await;
                if let Some(tx) = ack {
                    let _ = tx.send(self.current_summary().await);
                }
                false
            }
            SupervisorCommand::SetEnabled { enabled, ack } => {
                let mut next_spec = self.spec.clone();
                next_spec.enabled = enabled;
                if let Err(err) = self.persist_spec(&next_spec).await {
                    let _ = ack.send(Err(err));
                    return false;
                }
                self.spec = next_spec;
                self.snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .spec
                    .enabled = enabled;
                self.reset_and_reconnect(retry_at, debounce_deadline).await;
                let _ = ack.send(Ok(self.current_summary().await));
                false
            }
            SupervisorCommand::Reconnect { ack } => {
                if self.spec.enabled {
                    self.reset_and_reconnect(retry_at, debounce_deadline).await;
                }
                let _ = ack.send(self.current_summary().await);
                false
            }
            SupervisorCommand::AcceptPin { ack } => {
                let _ = ack.send(
                    self.accept_current_manifest_pin(retry_at, debounce_deadline)
                        .await,
                );
                false
            }
            SupervisorCommand::AuthCompleted { ack } => {
                self.snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .cached_auth_challenge = None;
                if self.spec.enabled {
                    self.reset_and_reconnect(retry_at, debounce_deadline).await;
                }
                let _ = ack.send(self.current_summary().await);
                false
            }
            SupervisorCommand::AuthRevoked { ack } => {
                *retry_at = None;
                *debounce_deadline = None;
                self.disconnect_active(true).await;
                if self.spec.enabled {
                    self.set_state(
                        McpServerState::NeedsAuth,
                        Some(
                            "OAuth credentials cleared; run `om mcp auth` to re-authorize"
                                .to_owned(),
                        ),
                        None,
                    );
                }
                let _ = ack.send(());
                false
            }
            SupervisorCommand::ResyncSkills => {
                if self.active.is_some() {
                    self.last_skills_hash = None;
                    self.refresh_active_catalog(retry_at, debounce_deadline)
                        .await;
                }
                false
            }
            SupervisorCommand::ConfigUpdated => {
                if self.active.is_some() && self.spec.request_timeout_secs.is_none() {
                    self.last_group_hash = None;
                    self.refresh_active_catalog(retry_at, debounce_deadline)
                        .await;
                }
                false
            }
            SupervisorCommand::Shutdown => true,
        }
    }

    async fn handle_runtime_auth_event(
        &mut self,
        event: RuntimeAuthEvent,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) {
        if self.active.is_none() || event.session_gen != self.current_session_gen {
            return;
        }
        let cached = event.challenge.map(|header| CachedAuthChallenge {
            header,
            from_tool_call: true,
            insufficient_scope: event.insufficient_scope,
        });
        if event.insufficient_scope {
            warn!(
                server = %self.name,
                tool = %event.tool_name,
                has_challenge = cached.is_some(),
                "MCP tool call reported insufficient OAuth scope; retaining active tools"
            );
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ch) = cached {
                snap.cached_auth_challenge = Some(ch);
            }
            snap.last_error = Some(format!(
                "Additional OAuth scope required; run `om mcp auth {}`",
                self.name
            ));
        } else {
            warn!(
                server = %self.name,
                tool = %event.tool_name,
                has_challenge = cached.is_some(),
                "MCP tool call required OAuth authorization; unmounting tools and transitioning to needs_auth"
            );
            if let Some(ch) = cached {
                self.snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .cached_auth_challenge = Some(ch);
            }
            *retry_at = None;
            *debounce_deadline = None;
            self.disconnect_active(true).await;
            self.set_state(
                McpServerState::NeedsAuth,
                Some(format!(
                    "OAuth authorization required; run `om mcp auth {}`",
                    self.name
                )),
                None,
            );
        }
    }

    async fn handle_unexpected_exit(
        &mut self,
        exit_res: &std::result::Result<
            std::result::Result<QuitReason, tokio::task::JoinError>,
            tokio::task::JoinError,
        >,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) {
        let uptime = self
            .active
            .as_ref()
            .map_or(Duration::ZERO, |a| a.connected_at.elapsed());
        self.active = None;
        self.catalog_changed_rx = None;
        self.current_session_gen = self.current_session_gen.saturating_add(1);
        self.live_slot.set(None);
        *debounce_deadline = None;
        if let Some(handle) = self.pending_stderr_task.take() {
            handle.abort();
        }
        if uptime >= HEALTHY_SESSION_RESET {
            self.consecutive_failures = 0;
        }
        let reason = format_session_exit_reason(exit_res);
        *retry_at = Some(self.record_connect_failure(&reason).await);
    }

    async fn attempt_connect(&mut self) -> Option<Instant> {
        self.set_state(McpServerState::Connecting, None, None);
        let (catalog_changed_tx, catalog_changed_rx) = mpsc::unbounded_channel();
        let recent_logs = Arc::clone(
            &self
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recent_logs,
        );
        let handler = McpClientHandler::new(
            self.name.clone(),
            Arc::clone(&self.progress),
            catalog_changed_tx,
            recent_logs,
        );

        let connect_result = match &self.spec.transport {
            McpTransportSpec::Stdio { .. } => self.connect_stdio(handler).await,
            McpTransportSpec::Http { .. } => self.connect_http(handler).await,
        };

        let (peer, cancel_token, exit_task) = match connect_result {
            Ok(session) => session,
            Err(ConnectOutcome::NeedsAuth { challenge, message }) => {
                self.unregister_catalog().await;
                if let Some(ch) = challenge {
                    self.snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .cached_auth_challenge = Some(ch);
                }
                self.set_state(McpServerState::NeedsAuth, Some(message), None);
                return None;
            }
            Err(ConnectOutcome::Transient(message)) => {
                return Some(self.record_connect_failure(&message).await);
            }
        };

        self.current_session_gen = self.current_session_gen.saturating_add(1);
        self.live_slot
            .set(Some((self.current_session_gen, peer.clone())));
        self.catalog_changed_rx = Some(catalog_changed_rx);
        self.active = Some(ActiveSession {
            peer,
            cancel_token,
            exit_task,
            connected_at: Instant::now(),
        });
        {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.connected_since_ms = Some(self.deps.host.now_ms());
            snap.next_retry_at_ms = None;
        }

        match self.sync_catalog_from_active().await {
            Ok(()) => {}
            Err(CatalogSyncError::NeedsAuth { challenge, message }) => {
                warn!(
                    server = %self.name,
                    "initial catalog discovery required OAuth authorization; transitioning to needs_auth"
                );
                if let Some(ch) = challenge {
                    self.snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .cached_auth_challenge = Some(ch);
                }
                self.disconnect_active(true).await;
                self.set_state(McpServerState::NeedsAuth, Some(message), None);
                return None;
            }
            Err(CatalogSyncError::Other(err)) => {
                warn!(server = %self.name, error = %err, "initial catalog discovery failed after connect");
                self.disconnect_active(false).await;
                return Some(self.record_connect_failure(&err.to_string()).await);
            }
        }

        self.consecutive_failures = 0;
        self.snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .consecutive_failures = 0;
        None
    }

    fn spawn_stdio_transport(
        &mut self,
        command: &str,
        args: &[String],
        cwd: Option<&str>,
        env: &BTreeMap<String, String>,
        secret_env: &BTreeMap<String, String>,
    ) -> std::result::Result<TokioChildProcess, ConnectOutcome> {
        let mut cmd = Command::new(command);
        cmd.args(args).env_clear();
        for (k, v) in self.deps.env.baseline() {
            cmd.env(k, v);
        }
        cmd.env("PYTHONUNBUFFERED", "1");
        for (k, v) in env {
            let expanded = self
                .deps
                .env
                .expand_placeholders(v, &format!("mcp:{}:env:{k}", self.name))
                .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;
            cmd.env(k, expanded);
        }
        for (k, v) in secret_env {
            cmd.env(k, v);
        }

        let resolved_cwd = resolve_stdio_cwd(&self.deps.workspace_dir, cwd)
            .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;
        cmd.current_dir(resolved_cwd);

        let mut wrapped = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(process_wrap::tokio::JobObject);
        wrapped.wrap(KillOnDrop);

        let (transport, stderr_opt) = TokioChildProcess::builder(wrapped)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                ConnectOutcome::Transient(format!("failed to spawn '{command}': {err}"))
            })?;

        let runtime_cfg = self.runtime_config();
        if let Some(stderr) = stderr_opt {
            if let Some(prev) = self.pending_stderr_task.take() {
                prev.abort();
            }
            let ring = Arc::clone(
                &self
                    .snapshot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stderr_tail,
            );
            self.pending_stderr_task = Some(spawn_bounded_pipe_drain(
                format!("mcp:{}", self.name),
                "stderr",
                stderr,
                Some((ring, runtime_cfg.max_stderr_lines)),
                MAX_STDERR_LINE_BYTES,
            ));
        }
        Ok(transport)
    }

    async fn connect_stdio(
        &mut self,
        handler: McpClientHandler,
    ) -> std::result::Result<
        (
            Peer<RoleClient>,
            RunningServiceCancellationToken,
            JoinHandle<std::result::Result<QuitReason, tokio::task::JoinError>>,
        ),
        ConnectOutcome,
    > {
        let (command, args, cwd, env) = match &self.spec.transport {
            McpTransportSpec::Stdio {
                command,
                args,
                cwd,
                env,
            } => (command.clone(), args.clone(), cwd.clone(), env.clone()),
            McpTransportSpec::Http { .. } => {
                return Err(ConnectOutcome::Transient(
                    "expected stdio transport".to_owned(),
                ));
            }
        };

        let secrets = self
            .deps
            .vault
            .load_secrets(&self.name)
            .await
            .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;

        let handshake_timeout = self.effective_handshake_timeout();
        let transport =
            self.spawn_stdio_transport(&command, &args, cwd.as_deref(), &env, &secrets.secret_env)?;
        let initial_outcome = serve_mcp_client(
            &self.shutdown,
            handshake_timeout,
            handler.clone(),
            transport,
            auto_lifecycle_mode(),
        )
        .await;

        let final_outcome = match initial_outcome {
            ServeClientOutcome::Failed(ref err)
                if matches!(err.as_ref(), ClientInitializeError::ConnectionClosed(_))
                    && !self.shutdown.is_cancelled() =>
            {
                let reason = err.to_string();
                warn!(
                    server = %self.name,
                    reason = %reason,
                    "stdio MCP server closed connection during server/discover; respawning with legacy initialize"
                );
                let fallback_transport = self.spawn_stdio_transport(
                    &command,
                    &args,
                    cwd.as_deref(),
                    &env,
                    &secrets.secret_env,
                )?;
                serve_mcp_client(
                    &self.shutdown,
                    handshake_timeout,
                    handler,
                    fallback_transport,
                    ClientLifecycleMode::Initialize,
                )
                .await
            }
            other => other,
        };

        let running = match final_outcome {
            ServeClientOutcome::Connected(running) => running,
            ServeClientOutcome::Failed(err) => {
                return Err(ConnectOutcome::Transient(format!(
                    "MCP stdio handshake failed: {}",
                    format_client_initialize_error(&err)
                )));
            }
            ServeClientOutcome::TimedOut => {
                return Err(ConnectOutcome::Transient(format!(
                    "MCP stdio handshake timed out after {handshake_timeout:?}"
                )));
            }
            ServeClientOutcome::Cancelled => {
                return Err(ConnectOutcome::Transient(
                    "MCP stdio handshake cancelled by shutdown".to_owned(),
                ));
            }
        };

        let peer = running.peer().clone();
        let cancel_token = running.cancellation_token();
        let exit_task = tokio::spawn(async move { running.waiting().await });
        Ok((peer, cancel_token, exit_task))
    }

    #[allow(clippy::too_many_lines)]
    async fn connect_http(
        &mut self,
        handler: McpClientHandler,
    ) -> std::result::Result<
        (
            Peer<RoleClient>,
            RunningServiceCancellationToken,
            JoinHandle<std::result::Result<QuitReason, tokio::task::JoinError>>,
        ),
        ConnectOutcome,
    > {
        let McpTransportSpec::Http {
            url,
            headers,
            oauth,
            allow_private_oauth_addresses,
        } = &self.spec.transport
        else {
            return Err(ConnectOutcome::Transient(
                "expected http transport".to_owned(),
            ));
        };

        let secrets = self
            .deps
            .vault
            .load_secrets(&self.name)
            .await
            .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;

        let custom_headers =
            build_http_headers(&self.name, headers, &secrets.secret_headers, &self.deps.env)
                .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;

        let mut client_builder = reqwest::Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .tcp_nodelay(true);
        if is_loopback_http_url(url.as_str()) {
            client_builder = client_builder.no_proxy();
        }
        let reqwest_client = client_builder.build().map_err(|err| {
            ConnectOutcome::Transient(format!("failed to build HTTP client: {err}"))
        })?;

        let handshake_timeout = self.effective_handshake_timeout();
        let has_static_auth = custom_headers.contains_key(&http::header::AUTHORIZATION);
        let config = StreamableHttpClientTransportConfig::with_uri(url.as_str())
            .custom_headers(custom_headers)
            .reinit_on_expired_session(true)
            .max_sse_event_size(MAX_HTTP_PAYLOAD_BYTES)
            .max_json_response_size(MAX_HTTP_PAYLOAD_BYTES)
            .max_error_response_size(MAX_HTTP_ERROR_BYTES);

        let outcome = if has_static_auth {
            let transport = StreamableHttpClientTransport::with_client(reqwest_client, config);
            serve_mcp_client(
                &self.shutdown,
                handshake_timeout,
                handler,
                transport,
                auto_lifecycle_mode(),
            )
            .await
        } else {
            let cred_store = self
                .deps
                .vault
                .oauth_credential_store(&self.name, Some(self.invalid_grant_tx.clone()));
            let cred_store_for_restore = cred_store.clone();
            let mut auth_manager = build_auth_manager(
                url,
                oauth.as_ref(),
                *allow_private_oauth_addresses,
                cred_store,
            )
            .await
            .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;
            let cached_challenge = self
                .snapshot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cached_auth_challenge
                .clone();
            let _ = restore_stored_oauth_credentials(
                &mut auth_manager,
                &cred_store_for_restore,
                oauth.as_ref(),
                secrets.oauth_client_secret.as_deref(),
                cached_challenge.as_ref().map(|c| c.header.as_str()),
            )
            .await
            .map_err(|e| ConnectOutcome::Transient(e.to_string()))?;
            let auth_client = AuthClient::new(reqwest_client, auth_manager);
            let transport = StreamableHttpClientTransport::with_client(auth_client, config);
            serve_mcp_client(
                &self.shutdown,
                handshake_timeout,
                handler,
                transport,
                auto_lifecycle_mode(),
            )
            .await
        };

        let running = match outcome {
            ServeClientOutcome::Connected(running) => running,
            ServeClientOutcome::Failed(err)
                if err.is_authorization_required() || err.auth_challenge().is_some() =>
            {
                let insufficient_scope = !err.is_authorization_required();
                let challenge = err.auth_challenge().map(|header| CachedAuthChallenge {
                    header: header.to_owned(),
                    from_tool_call: false,
                    insufficient_scope,
                });
                let message = if insufficient_scope {
                    format!(
                        "Additional OAuth scope required; run `om mcp auth {}`",
                        self.name
                    )
                } else {
                    format!(
                        "OAuth authorization required; run `om mcp auth {}`",
                        self.name
                    )
                };
                return Err(ConnectOutcome::NeedsAuth { challenge, message });
            }
            ServeClientOutcome::Failed(err) => {
                return Err(ConnectOutcome::Transient(format!(
                    "MCP HTTP handshake failed: {}",
                    format_client_initialize_error(&err)
                )));
            }
            ServeClientOutcome::TimedOut => {
                return Err(ConnectOutcome::Transient(format!(
                    "MCP HTTP handshake timed out after {handshake_timeout:?}"
                )));
            }
            ServeClientOutcome::Cancelled => {
                return Err(ConnectOutcome::Transient(
                    "MCP HTTP handshake cancelled by shutdown".to_owned(),
                ));
            }
        };

        let peer = running.peer().clone();
        let cancel_token = running.cancellation_token();
        let exit_task = tokio::spawn(async move { running.waiting().await });
        Ok((peer, cancel_token, exit_task))
    }

    async fn refresh_active_catalog(
        &mut self,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) {
        match self.sync_catalog_from_active().await {
            Ok(()) => {}
            Err(CatalogSyncError::NeedsAuth { challenge, message }) => {
                warn!(
                    server = %self.name,
                    "MCP catalog refresh required OAuth authorization; transitioning to needs_auth"
                );
                if let Some(ch) = challenge {
                    self.snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .cached_auth_challenge = Some(ch);
                }
                *retry_at = None;
                *debounce_deadline = None;
                self.disconnect_active(true).await;
                self.set_state(McpServerState::NeedsAuth, Some(message), None);
            }
            Err(CatalogSyncError::Other(err)) => {
                warn!(server = %self.name, error = %err, "MCP catalog refresh failed");
            }
        }
    }

    async fn await_discovery_rpc<T>(
        &self,
        op: &str,
        timeout: Duration,
        fut: impl std::future::Future<Output = std::result::Result<T, ServiceError>>,
    ) -> std::result::Result<T, CatalogSyncError> {
        match self
            .shutdown
            .run_until_cancelled(tokio::time::timeout(timeout, fut))
            .await
        {
            Some(Ok(Ok(val))) => Ok(val),
            Some(Ok(Err(err)))
                if err.is_authorization_required() || err.auth_challenge().is_some() =>
            {
                let insufficient_scope = !err.is_authorization_required();
                let challenge = err.auth_challenge().map(|header| CachedAuthChallenge {
                    header: header.to_owned(),
                    from_tool_call: false,
                    insufficient_scope,
                });
                let message = if insufficient_scope {
                    format!(
                        "Additional OAuth scope required; run `om mcp auth {}`",
                        self.name
                    )
                } else {
                    format!(
                        "OAuth authorization required; run `om mcp auth {}`",
                        self.name
                    )
                };
                Err(CatalogSyncError::NeedsAuth { challenge, message })
            }
            Some(Ok(Err(err))) => Err(CatalogSyncError::Other(McpError::Transport(format!(
                "{op} failed: {err}"
            )))),
            Some(Err(_)) => Err(CatalogSyncError::Other(McpError::Transport(format!(
                "{op} timed out after {timeout:?}"
            )))),
            None => Err(CatalogSyncError::Other(McpError::Transport(format!(
                "{op} cancelled by shutdown"
            )))),
        }
    }

    async fn sync_catalog_from_active(&mut self) -> std::result::Result<(), CatalogSyncError> {
        let Some(active) = self.active.as_ref() else {
            return Ok(());
        };
        let peer = active.peer.clone();
        let supports_skills = peer
            .peer_info()
            .is_some_and(|info| info.capabilities.supports_skills());
        let supports_tools = peer
            .peer_info()
            .is_none_or(|info| info.capabilities.tools.is_some() || !supports_skills);

        let handshake_timeout = self.effective_handshake_timeout();
        let raw_tools = if supports_tools {
            self.await_discovery_rpc("tools/list", handshake_timeout, peer.list_all_tools())
                .await?
        } else {
            Vec::new()
        };
        let raw_skills = if self.spec.mount_skills && supports_skills {
            self.await_discovery_rpc("skills/list", handshake_timeout, peer.list_all_skills())
                .await?
        } else {
            Vec::new()
        };

        let (server_info_label, server_desc, server_instructions) = extract_peer_metadata(&peer);
        let prepared = build_tool_bundle(self.deps.host.source_id(), &self.spec, &raw_tools);
        let planned_skills = plan_server_skills(&self.spec, &raw_skills);
        let manifest_sha =
            compute_manifest_sha256(&prepared.manifest_entries, &planned_skills.manifest_entries);
        let pin_outcome = self.evaluate_manifest_pin(&manifest_sha).await;

        let effective_claim = Some(resolve_group_claim(
            &self.spec,
            server_desc.as_deref(),
            &prepared.summaries,
        ));
        let effective_instructions =
            resolve_group_instructions(&self.spec, server_instructions.as_deref());

        let (state, pin_status, last_error, next_skills_snapshot) = match pin_outcome {
            PinEvaluation::Mount(status, warn_msg) => {
                self.mount_prepared_tools(
                    &prepared,
                    effective_claim,
                    effective_instructions,
                    &manifest_sha,
                )
                .await?;
                let updated_skills = self
                    .mount_planned_skills(&peer, planned_skills, handshake_timeout)
                    .await?;
                (McpServerState::Ready, status, warn_msg, updated_skills)
            }
            PinEvaluation::Block(msg) => {
                self.unregister_catalog().await;
                (
                    McpServerState::PinMismatch,
                    McpPinStatus::DriftBlocked,
                    Some(msg),
                    Some(summaries_blocked_by_pin(&planned_skills)),
                )
            }
        };

        self.commit_catalog_snapshot(
            state,
            pin_status,
            &manifest_sha,
            server_info_label,
            prepared,
            next_skills_snapshot,
            last_error.as_deref(),
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_catalog_snapshot(
        &self,
        state: McpServerState,
        pin_status: McpPinStatus,
        manifest_sha: &str,
        server_info_label: Option<String>,
        prepared: PreparedToolBundle,
        next_skills_snapshot: Option<Vec<McpSkillSummary>>,
        last_error: Option<&str>,
    ) {
        let now_ms = self.deps.host.now_ms();
        let (state_transition, catalog_changed, mounted_skills_count) = {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev_state = snap.state;
            let prev_manifest = snap.current_manifest_sha256.clone();
            let prev_pin = snap.pin_status;

            snap.state = state;
            if prev_state != state {
                snap.last_transition_ms = Some(now_ms);
            }
            snap.pin_status = pin_status;
            snap.pinned_manifest_sha256
                .clone_from(&self.pinned_manifest_sha256);
            snap.current_manifest_sha256 = Some(manifest_sha.to_owned());
            snap.server_info = server_info_label;
            snap.tools = prepared.summaries;
            if let Some(skills) = next_skills_snapshot {
                snap.skills = skills;
            }
            snap.consecutive_failures = 0;
            snap.next_retry_at_ms = None;
            snap.last_error = last_error.map(str::to_owned);

            let skills_count = snap
                .skills
                .iter()
                .filter(|s| s.status == McpSkillMountStatus::Mounted)
                .count();
            let changed = prev_manifest.as_deref() != Some(manifest_sha) || prev_pin != pin_status;
            (
                (prev_state != state).then_some(prev_state),
                changed,
                skills_count,
            )
        };

        if let Some(from) = state_transition {
            self.emit_state_changed(from, state, pin_status, 0, None, last_error);
        }
        if catalog_changed {
            self.deps.host.emit_signal(
                SIGNAL_CATALOG_CHANGED,
                json!({
                    "server": self.name,
                    "manifest_sha256": manifest_sha,
                    "pin_status": pin_status,
                    "tools_count": prepared.mounted_count,
                    "filtered_tools_count": prepared.filtered_count,
                    "skills_count": mounted_skills_count,
                }),
            );
        }
    }

    async fn mount_prepared_tools(
        &mut self,
        prepared: &PreparedToolBundle,
        effective_claim: Option<String>,
        effective_instructions: Option<String>,
        manifest_sha: &str,
    ) -> Result<()> {
        let effective_timeout = self
            .spec
            .request_timeout_secs
            .map(Duration::from_secs)
            .or_else(|| self.runtime_config().default_request_timeout());
        let exposure_tag = format!(
            "{:?}:{}",
            self.spec.exposure,
            effective_timeout.map_or(0, |d| d.as_secs())
        );
        let group_hash = compute_group_snapshot_sha256(
            &exposure_tag,
            effective_claim.as_deref(),
            effective_instructions.as_deref(),
            &self.spec.tool_effects,
            manifest_sha,
        );
        if self.last_group_hash.as_deref() == Some(group_hash.as_str()) {
            return Ok(());
        }
        if prepared.specs.is_empty() {
            self.deps
                .mounted
                .remove(&self.name, self.deps.host.as_ref())
                .await?;
        } else {
            let tools = build_tool_runtimes(
                &self.name,
                &prepared.specs,
                &self.live_slot,
                &self.progress,
                &self.runtime_auth_tx,
                effective_timeout,
            );
            let entries: Vec<CapabilitySpec> =
                prepared.specs.iter().map(|(_, s)| s.clone()).collect();
            let group = CapabilityGroup {
                name: self.name.clone(),
                exposure: self.spec.exposure,
                interface: None,
                claim: effective_claim,
                instructions: effective_instructions,
                entries,
                requires: Vec::new(),
            };
            self.deps
                .mounted
                .upsert(
                    self.name.clone(),
                    MountedMcpGroup { group, tools },
                    self.deps.host.as_ref(),
                )
                .await?;
            info!(
                server = %self.name,
                tools = prepared.mounted_count,
                filtered_tools = prepared.filtered_count,
                manifest = %&manifest_sha[..12.min(manifest_sha.len())],
                "mounted MCP capability group via ExtensionPlane"
            );
        }
        self.last_group_hash = Some(group_hash);
        Ok(())
    }

    async fn mount_planned_skills(
        &mut self,
        peer: &Peer<RoleClient>,
        planned_skills: crate::skills::PlannedSkillBundle,
        read_timeout: Duration,
    ) -> Result<Option<Vec<McpSkillSummary>>> {
        let skills_hash = compute_skills_snapshot_sha256(&planned_skills.manifest_entries);
        if self.last_skills_hash.as_deref() == Some(skills_hash.as_str()) {
            return Ok(None);
        }
        let summaries = if planned_skills.candidates.is_empty() {
            self.deps
                .mounted_skills
                .remove(&self.name, self.deps.host.as_ref())
                .await?;
            planned_skills.skipped
        } else {
            let materialized = materialize_server_skills(
                &self.name,
                peer,
                &self.deps.host,
                &planned_skills,
                &mut self.verified_skill_blobs,
                read_timeout,
                &self.shutdown,
            )
            .await;
            if self.shutdown.is_cancelled() {
                return Err(McpError::Transport(
                    "skill materialization cancelled by shutdown".to_owned(),
                ));
            }
            let mounted_count = materialized.specs.len();
            self.deps
                .mounted_skills
                .upsert(
                    self.name.clone(),
                    materialized.specs,
                    self.deps.host.as_ref(),
                )
                .await?;
            if mounted_count > 0 {
                info!(
                    server = %self.name,
                    skills = mounted_count,
                    "mounted MCP SEP-2640 skills via ExtensionPlane"
                );
            }
            materialized.summaries
        };
        self.last_skills_hash = Some(skills_hash);
        Ok(Some(summaries))
    }

    async fn evaluate_manifest_pin(&mut self, current_sha: &str) -> PinEvaluation {
        match self.spec.pin_policy {
            McpPinPolicy::Off => PinEvaluation::Mount(McpPinStatus::Unpinned, None),
            McpPinPolicy::Warn | McpPinPolicy::Strict => {
                let Some(pinned) = self.pinned_manifest_sha256.as_deref() else {
                    self.pinned_manifest_sha256 = Some(current_sha.to_owned());
                    let _ = self.persist_record().await;
                    return PinEvaluation::Mount(McpPinStatus::Pinned, None);
                };
                if pinned == current_sha {
                    return PinEvaluation::Mount(McpPinStatus::Pinned, None);
                }
                let msg = format!(
                    "MCP tool manifest changed for '{}' (pinned {}.. != current {}..)",
                    self.name,
                    &pinned[..12.min(pinned.len())],
                    &current_sha[..12.min(current_sha.len())],
                );
                match self.spec.pin_policy {
                    McpPinPolicy::Warn => {
                        warn!(server = %self.name, pinned = %pinned, current = %current_sha, "MCP manifest drift detected (policy=warn)");
                        PinEvaluation::Mount(McpPinStatus::DriftWarned, Some(msg))
                    }
                    McpPinPolicy::Strict => {
                        warn!(server = %self.name, pinned = %pinned, current = %current_sha, "MCP manifest drift blocked (policy=strict)");
                        PinEvaluation::Block(format!(
                            "{msg}; run `om mcp pin-accept {}` to trust the updated tools",
                            self.name
                        ))
                    }
                    McpPinPolicy::Off => PinEvaluation::Mount(McpPinStatus::Unpinned, None),
                }
            }
        }
    }

    async fn accept_current_manifest_pin(
        &mut self,
        retry_at: &mut Option<Instant>,
        debounce_deadline: &mut Option<Instant>,
    ) -> Result<McpServerSummary> {
        let current = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .current_manifest_sha256
            .clone()
            .ok_or_else(|| {
                McpError::InvalidArgument(format!(
                    "MCP server '{}' has no discovered tool manifest to accept yet",
                    self.name
                ))
            })?;
        self.pinned_manifest_sha256 = Some(current);
        self.persist_record().await?;
        self.last_group_hash = None;
        self.last_skills_hash = None;
        if self.active.is_some() {
            match self.sync_catalog_from_active().await {
                Ok(()) => {}
                Err(CatalogSyncError::NeedsAuth { challenge, message }) => {
                    if let Some(ch) = challenge {
                        self.snapshot
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .cached_auth_challenge = Some(ch);
                    }
                    *retry_at = None;
                    *debounce_deadline = None;
                    self.disconnect_active(true).await;
                    self.set_state(McpServerState::NeedsAuth, Some(message.clone()), None);
                    return Err(McpError::AuthRequired(message));
                }
                Err(CatalogSyncError::Other(err)) => return Err(err),
            }
        } else {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.pinned_manifest_sha256
                .clone_from(&self.pinned_manifest_sha256);
            snap.pin_status = McpPinStatus::Pinned;
        }
        Ok(self.current_summary().await)
    }

    async fn persist_record(&self) -> Result<()> {
        self.persist_spec(&self.spec).await
    }

    async fn persist_spec(&self, spec: &McpServerSpec) -> Result<()> {
        let record = StoredServerRecord {
            spec: spec.clone(),
            pinned_manifest_sha256: self.pinned_manifest_sha256.clone(),
        };
        let encoded = serde_json::to_value(&record)
            .map_err(|err| McpError::Transport(format!("serialize MCP record failed: {err}")))?;
        let key = format!("{MCP_STATE_PREFIX}{}", self.name);
        self.deps.host.state_set(&key, encoded).await
    }

    fn runtime_config(&self) -> McpRuntimeConfig {
        self.deps
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn effective_handshake_timeout(&self) -> Duration {
        self.deps
            .handshake_timeout_override
            .unwrap_or_else(|| self.runtime_config().handshake_timeout())
    }

    async fn record_connect_failure(&mut self, reason: &str) -> Instant {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let threshold = self.runtime_config().circuit_breaker_threshold;
        let delay =
            compute_jittered_backoff(self.consecutive_failures, BASE_BACKOFF_MS, MAX_BACKOFF_MS);
        let now_ms = self.deps.host.now_ms();
        if self.consecutive_failures >= threshold {
            warn!(
                server = %self.name,
                failures = self.consecutive_failures,
                threshold,
                error = %reason,
                "MCP circuit breaker tripped; unregistering capability group and skills"
            );
            self.unregister_catalog().await;
            let retry_ms = i64::try_from(MAX_BACKOFF_MS).unwrap_or(0);
            self.set_state(
                McpServerState::CircuitOpen,
                Some(reason.to_owned()),
                Some(now_ms.saturating_add(retry_ms)),
            );
            Instant::now() + Duration::from_millis(MAX_BACKOFF_MS)
        } else {
            warn!(
                server = %self.name,
                failures = self.consecutive_failures,
                retry_ms = delay.as_millis(),
                error = %reason,
                "MCP server degraded; retaining group during transient reconnect backoff"
            );
            let retry_ms = i64::try_from(delay.as_millis()).unwrap_or(0);
            self.set_state(
                McpServerState::Degraded,
                Some(reason.to_owned()),
                Some(now_ms.saturating_add(retry_ms)),
            );
            Instant::now() + delay
        }
    }

    async fn disconnect_active(&mut self, unregister: bool) {
        self.current_session_gen = self.current_session_gen.saturating_add(1);
        self.live_slot.set(None);
        self.catalog_changed_rx = None;
        if let Some(mut active) = self.active.take() {
            active.cancel_token.cancel();
            if tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, &mut active.exit_task)
                .await
                .is_err()
            {
                active.exit_task.abort();
                let _ = active.exit_task.await;
            }
        }
        if let Some(handle) = self.pending_stderr_task.take() {
            handle.abort();
        }
        self.snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .connected_since_ms = None;
        if unregister {
            self.unregister_catalog().await;
        }
    }

    async fn unregister_catalog(&mut self) {
        let _ = self
            .deps
            .mounted
            .remove(&self.name, self.deps.host.as_ref())
            .await;
        let _ = self
            .deps
            .mounted_skills
            .remove(&self.name, self.deps.host.as_ref())
            .await;
        self.last_group_hash = None;
        self.last_skills_hash = None;
        let mut snap = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snap.tools.clear();
        snap.skills.clear();
    }

    fn set_state(
        &self,
        state: McpServerState,
        last_error: Option<String>,
        next_retry_at_ms: Option<i64>,
    ) {
        let now_ms = self.deps.host.now_ms();
        let (transition, pin_status) = {
            let mut snap = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = snap.state;
            snap.state = state;
            if prev != state {
                snap.last_transition_ms = Some(now_ms);
            }
            if !matches!(state, McpServerState::Ready | McpServerState::PinMismatch) {
                snap.connected_since_ms = None;
            }
            snap.consecutive_failures = self.consecutive_failures;
            snap.next_retry_at_ms = next_retry_at_ms;
            snap.last_error.clone_from(&last_error);
            ((prev != state).then_some(prev), snap.pin_status)
        };
        if let Some(from) = transition {
            self.emit_state_changed(
                from,
                state,
                pin_status,
                self.consecutive_failures,
                next_retry_at_ms,
                last_error.as_deref(),
            );
        }
        drop(last_error);
    }

    fn emit_state_changed(
        &self,
        from: McpServerState,
        to: McpServerState,
        pin_status: McpPinStatus,
        consecutive_failures: u32,
        next_retry_at_ms: Option<i64>,
        last_error: Option<&str>,
    ) {
        self.deps.host.emit_signal(
            SIGNAL_SERVER_STATE_CHANGED,
            json!({
                "server": self.name,
                "from": from,
                "to": to,
                "pin_status": pin_status,
                "consecutive_failures": consecutive_failures,
                "next_retry_at_ms": next_retry_at_ms,
                "last_error": last_error,
            }),
        );
    }

    async fn current_summary(&self) -> McpServerSummary {
        let has_oauth = self.deps.vault.has_oauth_tokens(&self.name).await;
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_summary(has_oauth)
    }
}

enum ConnectOutcome {
    NeedsAuth {
        challenge: Option<CachedAuthChallenge>,
        message: String,
    },
    Transient(String),
}

enum CatalogSyncError {
    NeedsAuth {
        challenge: Option<CachedAuthChallenge>,
        message: String,
    },
    Other(McpError),
}

impl From<McpError> for CatalogSyncError {
    fn from(err: McpError) -> Self {
        Self::Other(err)
    }
}

enum ServeClientOutcome<S: rmcp::service::Service<RoleClient>> {
    Connected(RunningService<RoleClient, S>),
    Failed(Box<ClientInitializeError>),
    TimedOut,
    Cancelled,
}

fn auto_lifecycle_mode() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
    }
}

async fn serve_mcp_client<T, E, A>(
    shutdown: &CancelToken,
    handshake_timeout: Duration,
    handler: McpClientHandler,
    transport: T,
    lifecycle: ClientLifecycleMode,
) -> ServeClientOutcome<McpClientHandler>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    match shutdown
        .run_until_cancelled(tokio::time::timeout(
            handshake_timeout,
            serve_client_with_lifecycle(handler, transport, lifecycle),
        ))
        .await
    {
        Some(Ok(Ok(running))) => ServeClientOutcome::Connected(running),
        Some(Ok(Err(err))) => ServeClientOutcome::Failed(Box::new(err)),
        Some(Err(_)) => ServeClientOutcome::TimedOut,
        None => ServeClientOutcome::Cancelled,
    }
}

fn format_client_initialize_error(err: &ClientInitializeError) -> String {
    match err {
        ClientInitializeError::LegacyFallbackFailed { discover, fallback } => format!(
            "server/discover failed ({}); legacy initialize fallback also failed ({})",
            format_client_initialize_error(discover),
            format_client_initialize_error(fallback),
        ),
        other => other.to_string(),
    }
}

fn format_session_exit_reason(
    exit_res: &std::result::Result<
        std::result::Result<QuitReason, tokio::task::JoinError>,
        tokio::task::JoinError,
    >,
) -> String {
    match exit_res {
        Ok(Ok(QuitReason::Closed)) => "MCP session closed by upstream".to_owned(),
        Ok(Ok(QuitReason::Cancelled)) => "MCP session cancelled".to_owned(),
        Ok(Ok(QuitReason::JoinError(err))) => format!("MCP session task failed: {err}"),
        Ok(Ok(_)) => "MCP session ended unexpectedly".to_owned(),
        Ok(Err(err)) | Err(err) => format!("MCP session monitor failed: {err}"),
    }
}

fn transport_target_key(transport: &McpTransportSpec) -> (&'static str, &str) {
    match transport {
        McpTransportSpec::Stdio { command, .. } => ("stdio", command.as_str()),
        McpTransportSpec::Http { url, .. } => ("http", url.as_str()),
    }
}

enum PinEvaluation {
    Mount(McpPinStatus, Option<String>),
    Block(String),
}

struct PreparedToolBundle {
    specs: Vec<(String, CapabilitySpec)>,
    manifest_entries: Vec<ToolManifestEntry>,
    summaries: Vec<McpToolSummary>,
    mounted_count: usize,
    filtered_count: usize,
}

fn extract_peer_metadata(
    peer: &Peer<RoleClient>,
) -> (Option<String>, Option<String>, Option<String>) {
    let peer_info = peer.peer_info();
    let label = peer_info.as_ref().and_then(|info| {
        info.server_info
            .as_ref()
            .map(|s| format!("{} {}", s.name, s.version))
    });
    let desc = peer_info
        .as_ref()
        .and_then(|info| info.server_info.as_ref())
        .and_then(|s| s.description.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let instructions = peer_info
        .as_ref()
        .and_then(|info| info.instructions.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (label, desc, instructions)
}

fn build_tool_bundle(
    source_id: &SourceId,
    spec: &McpServerSpec,
    raw_tools: &[Tool],
) -> PreparedToolBundle {
    let allow_set: HashSet<&str> = spec.allow_tools.iter().map(String::as_str).collect();
    let deny_set: HashSet<&str> = spec.deny_tools.iter().map(String::as_str).collect();

    let mut sorted_tools: Vec<&Tool> = raw_tools.iter().collect();
    sorted_tools.sort_by(|a, b| a.name.as_ref().cmp(b.name.as_ref()));

    let mut mounted_tools = Vec::new();
    let mut excluded_tools = Vec::new();
    for tool in sorted_tools {
        let name = tool.name.as_ref();
        if deny_set.contains(name) {
            excluded_tools.push((tool, "denied by deny_tools"));
        } else if !allow_set.is_empty() && !allow_set.contains(name) {
            excluded_tools.push((tool, "not in allow_tools"));
        } else {
            mounted_tools.push(tool);
        }
    }

    let mut used_names = HashSet::with_capacity(mounted_tools.len());
    let mut specs = Vec::with_capacity(mounted_tools.len());
    let mut manifest_entries = Vec::with_capacity(mounted_tools.len());
    let mut summaries = Vec::with_capacity(mounted_tools.len() + excluded_tools.len());

    for tool in mounted_tools {
        let raw_name = tool.name.as_ref().to_owned();
        let cap_name = sanitize_mcp_tool_name(&raw_name, &mut used_names);
        let raw_desc = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("MCP tool");
        let description = if cap_name == raw_name {
            raw_desc.to_owned()
        } else {
            format!("[mcp: {raw_name}] {raw_desc}")
        };
        let params_schema = normalize_mcp_input_schema(&tool.input_schema);
        let encoded_name = encode_remote_capability_name(source_id, &spec.name, &cap_name);
        let read_only_hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        let effect = resolve_mcp_tool_effect(spec, &raw_name, read_only_hint);

        let cap_spec = CapabilitySpec {
            name: cap_name.clone(),
            description: description.clone(),
            params_schema: params_schema.clone(),
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: proto::capability::InterruptPolicy::Cancel,
            effect: effect.clone(),
            surface: proto::InvocationSurface::Direct,
        };
        manifest_entries.push(ToolManifestEntry {
            raw_name: raw_name.clone(),
            capability_name: cap_name.clone(),
            description: description.clone(),
            params_schema: params_schema.clone(),
            read_only_hint,
        });
        summaries.push(McpToolSummary {
            raw_name: raw_name.clone(),
            capability_name: cap_name,
            encoded_name,
            description,
            input_schema: Some(params_schema),
            mounted: true,
            filter_reason: None,
            effect,
        });
        specs.push((raw_name, cap_spec));
    }

    let mounted_count = specs.len();
    let filtered_count = excluded_tools.len();
    for (tool, reason) in excluded_tools {
        let raw_name = tool.name.as_ref().to_owned();
        let description = tool
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("MCP tool")
            .to_owned();
        let params_schema = normalize_mcp_input_schema(&tool.input_schema);
        let read_only_hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        let effect = resolve_mcp_tool_effect(spec, &raw_name, read_only_hint);
        summaries.push(McpToolSummary {
            raw_name,
            capability_name: String::new(),
            encoded_name: String::new(),
            description,
            input_schema: Some(params_schema),
            mounted: false,
            filter_reason: Some(reason.to_owned()),
            effect,
        });
    }

    PreparedToolBundle {
        specs,
        manifest_entries,
        summaries,
        mounted_count,
        filtered_count,
    }
}

fn build_tool_runtimes(
    server_name: &str,
    specs: &[(String, CapabilitySpec)],
    live_slot: &Arc<McpLiveSlot>,
    progress: &Arc<ProgressHeartbeats>,
    runtime_auth_tx: &mpsc::UnboundedSender<RuntimeAuthEvent>,
    request_timeout: Option<Duration>,
) -> HashMap<String, Arc<McpToolRuntime>> {
    specs
        .iter()
        .map(|(raw_name, cap_spec)| {
            let runtime = Arc::new(McpToolRuntime::new(
                cap_spec.clone(),
                raw_name.clone(),
                server_name.to_owned(),
                Arc::clone(live_slot),
                Arc::clone(progress),
                runtime_auth_tx.clone(),
                request_timeout,
            ));
            (runtime.spec().name.clone(), runtime)
        })
        .collect()
}

fn resolve_group_claim(
    spec: &McpServerSpec,
    server_desc: Option<&str>,
    tools: &[McpToolSummary],
) -> String {
    if let Some(explicit) = spec
        .claim
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return truncate_utf8(explicit, MAX_CLAIM_BYTES);
    }
    if let Some(desc) = server_desc.map(str::trim).filter(|s| !s.is_empty()) {
        return truncate_utf8(desc, MAX_CLAIM_BYTES);
    }
    let mounted: Vec<&McpToolSummary> = tools.iter().filter(|t| t.mounted).collect();
    if mounted.is_empty() {
        return truncate_utf8(
            &format!("MCP server '{}' (0 tools).", spec.name),
            MAX_CLAIM_BYTES,
        );
    }
    let tool_noun = if mounted.len() == 1 { "tool" } else { "tools" };
    let mut out = format!(
        "MCP server '{}' ({} {tool_noun}): ",
        spec.name,
        mounted.len()
    );
    for (listed, tool) in mounted.iter().enumerate() {
        let sep = if listed == 0 { "" } else { ", " };
        let remaining_after = mounted.len().saturating_sub(listed + 1);
        let tail_reserve = if remaining_after > 0 {
            format!(", ... (+{remaining_after} more)").len()
        } else {
            0
        };
        if out.len() + sep.len() + tool.capability_name.len() + tail_reserve > MAX_CLAIM_BYTES {
            let omitted = mounted.len().saturating_sub(listed);
            if listed > 0 {
                let _ = write!(out, ", ... (+{omitted} more)");
            }
            break;
        }
        out.push_str(sep);
        out.push_str(&tool.capability_name);
    }
    truncate_utf8(&out, MAX_CLAIM_BYTES)
}

fn resolve_group_instructions(
    spec: &McpServerSpec,
    server_instructions: Option<&str>,
) -> Option<String> {
    let raw = spec
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(server_instructions)?;
    Some(truncate_utf8(raw, MAX_INSTRUCTIONS_BYTES))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn build_http_headers(
    server_name: &str,
    plain: &BTreeMap<String, String>,
    secret: &BTreeMap<String, String>,
    env: &McpEnvSnapshot,
) -> Result<HashMap<HeaderName, HeaderValue>> {
    let mut out = HashMap::with_capacity(plain.len() + secret.len());
    for (k, v) in plain {
        let expanded = env.expand_placeholders(v, &format!("mcp:{server_name}:header:{k}"))?;
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|err| {
            McpError::InvalidArgument(format!("invalid HTTP header name '{k}': {err}"))
        })?;
        let value = HeaderValue::from_str(&expanded).map_err(|err| {
            McpError::InvalidArgument(format!("invalid HTTP header value for '{k}': {err}"))
        })?;
        out.insert(name, value);
    }
    for (k, v) in secret {
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|err| {
            McpError::InvalidArgument(format!("invalid secret HTTP header name '{k}': {err}"))
        })?;
        let value = HeaderValue::from_str(v).map_err(|err| {
            McpError::InvalidArgument(format!("invalid secret HTTP header value for '{k}': {err}"))
        })?;
        out.insert(name, value);
    }
    Ok(out)
}

fn resolve_stdio_cwd(workspace_dir: &Path, configured: Option<&str>) -> Result<PathBuf> {
    let target = match configured.map(str::trim).filter(|s| !s.is_empty()) {
        None => workspace_dir.to_path_buf(),
        Some(raw) => {
            let path = Path::new(raw);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                workspace_dir.join(path)
            }
        }
    };
    if !target.is_dir() {
        return Err(McpError::InvalidArgument(format!(
            "stdio working directory '{}' does not exist or is not a directory",
            target.display()
        )));
    }
    Ok(target)
}

fn earliest_deadline(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}
