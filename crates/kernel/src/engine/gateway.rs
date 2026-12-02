// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport-agnostic `Gateway` core enforcing token policies, `SourceId` anti-spoofing,
//! non-blocking point-to-point `ServerFrame` routing, and three-plane separation.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use proto::capability::CapabilitySpec;
use proto::event::{BlobData, Event, EventKind, Part, Source};
use proto::wire::{
    CapabilityInbound, CapabilityOutbound, ClientFrame, ControlRequest, ControlResponse,
    ServerFrame, StreamFrame,
};
use proto::{BlobId, JobId, SourceId, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::engine::queue::{Interrupt, InterruptKind, InterruptQueue, Priority};
use crate::error::{KernelError, Result};
use crate::oracle::Oracle;
use crate::store::{
    AppendOutcome, BlobStore, EventStore, NewEvent, StateStore, Timeline, pin_event_blobs,
};
use crate::telemetry::{RuntimeMetrics, Telemetry};
use crate::worker::{CapabilityRegistry, CapabilitySession, JobKind, WorkerPool};

/// Per-token authorization policy binding a bearer secret to a specific `SourceId` and plane set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPolicy {
    /// Authenticated `SourceId` bound to this token.
    pub source_id: SourceId,
    /// Grants access to the conversational Data Plane (`Send`, `Sync`, `Cancel`, `Stream`).
    pub allow_data: bool,
    /// Grants access to the administrative and binary Control Plane (`ControlRequest`, blobs).
    pub allow_control: bool,
    /// Grants access to the remote Capability Plane (`Register`, `InvokeResult`).
    pub allow_capability: bool,
}

impl TokenPolicy {
    /// Grants Data Plane access only for `source_id`.
    pub fn data_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: false,
            allow_capability: false,
        }
    }

    /// Grants Capability Plane access only for `source_id`.
    pub fn capability_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: false,
            allow_control: false,
            allow_capability: true,
        }
    }

    /// Grants Data, Control, and Capability Plane access for `source_id`.
    pub fn full(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: true,
            allow_capability: true,
        }
    }
}

struct DataSessionEntry {
    source: Source,
    tx: mpsc::Sender<ServerFrame>,
}

struct DataPlaneState {
    sessions: BTreeMap<u64, DataSessionEntry>,
    active_sources: Arc<[Source]>,
}

impl Default for DataPlaneState {
    fn default() -> Self {
        Self {
            sessions: BTreeMap::new(),
            active_sources: Arc::from([]),
        }
    }
}

impl DataPlaneState {
    fn rebuild_active_sources(&mut self) {
        let mut by_id: BTreeMap<SourceId, Source> = BTreeMap::new();
        for entry in self.sessions.values() {
            by_id.insert(entry.source.id.clone(), entry.source.clone());
        }
        let deduped: Vec<Source> = by_id.into_values().collect();
        self.active_sources = Arc::from(deduped);
    }
}

/// Active Data Plane client session handle.
///
/// Automatically unregisters itself from [`Gateway`] when dropped or explicitly disconnected.
pub struct DataSession {
    gateway: Arc<Gateway>,
    session_id: u64,
    source: Source,
    tx: mpsc::Sender<ServerFrame>,
    closed: bool,
}

impl std::fmt::Debug for DataSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataSession")
            .field("session_id", &self.session_id)
            .field("source", &self.source)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl DataSession {
    /// Unique monotonic identifier of this connection session.
    #[inline]
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Authenticated [`Source`] bound to this session.
    #[inline]
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Authenticated [`SourceId`] bound to this session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source.id
    }

    /// Explicitly closes and unregisters this Data Plane session.
    pub fn disconnect(mut self) {
        self.closed = true;
        self.gateway.remove_data_session(self.session_id);
    }
}

impl Drop for DataSession {
    fn drop(&mut self) {
        if !self.closed {
            self.gateway.remove_data_session(self.session_id);
        }
    }
}

pub(crate) struct GatewayInit {
    pub(crate) events: Arc<dyn EventStore>,
    pub(crate) state: Arc<dyn StateStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) oracle: Arc<dyn Oracle>,
    pub(crate) telemetry: Arc<dyn Telemetry>,
    pub(crate) metrics: Arc<RuntimeMetrics>,
    pub(crate) capabilities: Arc<CapabilityRegistry>,
    pub(crate) workers: Arc<WorkerPool>,
    pub(crate) inbox: Arc<InterruptQueue>,
    pub(crate) session_buffer_capacity: usize,
    pub(crate) max_sync_batch: usize,
}

/// Pure-Rust transport-agnostic gateway routing Data, Control, and Capability planes.
pub struct Gateway {
    events: Arc<dyn EventStore>,
    state: Arc<dyn StateStore>,
    blobs: Arc<dyn BlobStore>,
    oracle: Arc<dyn Oracle>,
    telemetry: Arc<dyn Telemetry>,
    metrics: Arc<RuntimeMetrics>,
    capabilities: Arc<CapabilityRegistry>,
    workers: Arc<WorkerPool>,
    inbox: Arc<InterruptQueue>,
    tokens: RwLock<HashMap<String, TokenPolicy>>,
    data_plane: RwLock<DataPlaneState>,
    session_buffer_capacity: usize,
    max_sync_batch: usize,
    next_session_id: AtomicU64,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("active_sources", &self.active_sources().len())
            .field("session_buffer_capacity", &self.session_buffer_capacity)
            .field("max_sync_batch", &self.max_sync_batch)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    pub(crate) fn new(init: GatewayInit) -> Self {
        Self {
            events: init.events,
            state: init.state,
            blobs: init.blobs,
            oracle: init.oracle,
            telemetry: init.telemetry,
            metrics: init.metrics,
            capabilities: init.capabilities,
            workers: init.workers,
            inbox: init.inbox,
            tokens: RwLock::new(HashMap::new()),
            data_plane: RwLock::new(DataPlaneState::default()),
            session_buffer_capacity: init.session_buffer_capacity.max(1),
            max_sync_batch: init.max_sync_batch.max(1),
            next_session_id: AtomicU64::new(1),
        }
    }

    /// Installs or updates a bearer token's [`TokenPolicy`].
    pub fn set_token(&self, token: impl Into<String>, policy: TokenPolicy) {
        self.tokens
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(token.into(), policy);
    }

    /// Revokes a bearer token if present.
    pub fn revoke_token(&self, token: &str) -> bool {
        self.tokens
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token)
            .is_some()
    }

    /// Validates `token` and returns its [`TokenPolicy`].
    pub fn authenticate(&self, token: &str) -> Result<TokenPolicy> {
        if token.is_empty() {
            return Err(KernelError::Unauthorized("missing bearer token".to_owned()));
        }
        self.tokens
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
            .cloned()
            .ok_or_else(|| KernelError::Unauthorized("invalid bearer token".to_owned()))
    }

    /// Returns an `O(1)` reference-counted snapshot of currently connected Data Plane sources.
    pub fn active_sources(&self) -> Arc<[Source]> {
        Arc::clone(
            &self
                .data_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_sources,
        )
    }

    /// Authenticates and opens a bounded Data Plane session for `source`.
    pub fn connect_data(
        self: &Arc<Self>,
        token: &str,
        source: Source,
    ) -> Result<(DataSession, mpsc::Receiver<ServerFrame>)> {
        let policy = self.authenticate(token)?;
        if !policy.allow_data {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks data-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot connect as '{}'",
                policy.source_id, source.id
            )));
        }

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(self.session_buffer_capacity);

        {
            let mut state = self
                .data_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.sessions.insert(
                session_id,
                DataSessionEntry {
                    source: source.clone(),
                    tx: tx.clone(),
                },
            );
            state.rebuild_active_sources();
            self.metrics.set_active_data_sessions(state.sessions.len());
        }

        Ok((
            DataSession {
                gateway: Arc::clone(self),
                session_id,
                source,
                tx,
                closed: false,
            },
            rx,
        ))
    }

    fn remove_data_session(&self, session_id: u64) {
        let mut state = self
            .data_plane
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.sessions.remove(&session_id).is_some() {
            state.rebuild_active_sources();
            self.metrics.set_active_data_sessions(state.sessions.len());
        }
    }

    /// Pushes a live incremental [`StreamFrame`] point-to-point to all sessions matching `target`.
    ///
    /// Uses non-blocking `try_send` so a stalled client socket never backpressures `Engine`,
    /// incrementing `dropped_stream_frames_total` when a slow client's bounded buffer overflows.
    pub fn push_stream(&self, target: &SourceId, turn_id: u64, frame: &StreamFrame) {
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in state.sessions.values() {
            if &entry.source.id == target
                && let Err(TrySendError::Full(_)) = entry.tx.try_send(ServerFrame::Stream {
                    turn_id,
                    frame: frame.clone(),
                })
            {
                self.metrics.inc_dropped_stream_frames();
            }
        }
    }

    /// Pushes an authoritative persisted main-timeline [`Event`] point-to-point to sessions
    /// matching `event.source`, ignoring background job sub-tape events.
    pub fn push_event(&self, event: &Event) {
        if event.job_id.is_some() {
            return;
        }
        let Some(source) = &event.source else {
            return;
        };
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in state.sessions.values() {
            if entry.source.id == source.id {
                let _ = entry.tx.try_send(ServerFrame::Event {
                    event: event.clone(),
                });
            }
        }
    }

    /// Submits an internal or peripheral input trigger (`cron`, `webhook`, `sensor`) through the
    /// authoritative pin-before-append + idempotency + `InterruptQueue` pipeline.
    pub async fn submit_trigger(
        &self,
        priority: Priority,
        source: Source,
        parts: Vec<Part>,
        idempotency_key: Option<String>,
    ) -> Result<AppendOutcome> {
        if parts.is_empty() {
            return Err(KernelError::InvalidArgument(
                "trigger 'parts' must not be empty".to_owned(),
            ));
        }

        let kind = EventKind::User { parts };
        pin_event_blobs(self.blobs.as_ref(), &kind).await?;

        let outcome = self
            .events
            .append(NewEvent {
                job_id: None,
                source: Some(source),
                kind,
                interrupted: false,
                idempotency_key,
            })
            .await?;

        if let AppendOutcome::Created(ref event) = outcome {
            self.push_event(event);
            self.inbox.push(Interrupt {
                priority,
                kind: InterruptKind::Input(event.clone()),
            });
        }
        Ok(outcome)
    }

    /// Processes a [`ClientFrame`] received over an authenticated [`DataSession`].
    pub async fn handle_client_frame(
        &self,
        session: &DataSession,
        frame: ClientFrame,
    ) -> Result<()> {
        match frame {
            ClientFrame::Sync { since_id, limit } => {
                let clamped = usize::try_from(limit)
                    .unwrap_or(self.max_sync_batch)
                    .clamp(1, self.max_sync_batch);
                let mut events = self
                    .events
                    .list_since(
                        Timeline::Main {
                            source_id: Some(session.source_id().as_str()),
                        },
                        since_id,
                        clamped.saturating_add(1),
                    )
                    .await?;
                let has_more = events.len() > clamped;
                if has_more {
                    events.truncate(clamped);
                }
                let _ = session
                    .tx
                    .send(ServerFrame::Sync { events, has_more })
                    .await;
                Ok(())
            }
            ClientFrame::Send {
                idempotency_key,
                parts,
                source,
            } => {
                if source.id != *session.source_id() {
                    return Err(KernelError::Unauthorized(format!(
                        "session '{}' cannot spoof source '{}'",
                        session.source_id(),
                        source.id
                    )));
                }
                if idempotency_key.trim().is_empty() {
                    return Err(KernelError::InvalidArgument(
                        "'idempotency_key' must not be empty".to_owned(),
                    ));
                }
                let outcome = self
                    .submit_trigger(
                        Priority::Urgent,
                        source,
                        parts,
                        Some(idempotency_key.clone()),
                    )
                    .await?;
                let _ = session
                    .tx
                    .send(ServerFrame::Ack {
                        idempotency_key,
                        event_id: outcome.event().id,
                    })
                    .await;
                Ok(())
            }
            ClientFrame::Cancel => {
                self.inbox.push(Interrupt {
                    priority: Priority::Urgent,
                    kind: InterruptKind::Cancel {
                        source_id: session.source_id().clone(),
                    },
                });
                Ok(())
            }
        }
    }

    /// Authenticates a remote capability provider and registers its [`CapabilitySpec`] set.
    pub fn connect_capability(
        &self,
        token: &str,
        source: &Source,
        capabilities: Vec<CapabilitySpec>,
    ) -> Result<(CapabilitySession, mpsc::Receiver<CapabilityInbound>)> {
        let policy = self.authenticate(token)?;
        if !policy.allow_capability {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks capability-plane permission",
                policy.source_id
            )));
        }
        if policy.source_id != source.id {
            return Err(KernelError::Unauthorized(format!(
                "token bound to '{}' cannot register capabilities as '{}'",
                policy.source_id, source.id
            )));
        }

        let (inbound_tx, inbound_rx) = mpsc::channel(self.session_buffer_capacity);
        let session = self
            .capabilities
            .register_remote(source, capabilities, &inbound_tx);
        Ok((session, inbound_rx))
    }

    /// Routes an incoming [`CapabilityOutbound`] result frame for an active [`CapabilitySession`].
    pub fn handle_capability_outbound(
        &self,
        session: &CapabilitySession,
        frame: CapabilityOutbound,
    ) -> Result<bool> {
        match &frame {
            CapabilityOutbound::Register { source, .. } if source.id != *session.source_id() => {
                Err(KernelError::Unauthorized(format!(
                    "capability session '{}' cannot re-register as '{}'",
                    session.source_id(),
                    source.id
                )))
            }
            CapabilityOutbound::Register { .. } => Err(KernelError::InvalidArgument(
                "initial registration must use connect_capability".to_owned(),
            )),
            CapabilityOutbound::InvokeProgress { call_id, message } => Ok(self
                .capabilities
                .record_remote_progress(session.source_id(), call_id, message.as_deref())),
            CapabilityOutbound::InvokeResult { .. } => Ok(self
                .capabilities
                .complete_remote_call(session.source_id(), frame)),
        }
    }

    /// Uploads a raw binary [`BlobData`] asset over the Control Plane.
    pub async fn upload_blob(&self, token: &str, data: BlobData) -> Result<BlobId> {
        self.require_control(token)?;
        self.blobs.put(data).await
    }

    /// Downloads a raw binary [`BlobData`] asset over the Control Plane.
    pub async fn download_blob(&self, token: &str, id: &BlobId) -> Result<BlobData> {
        self.require_control(token)?;
        self.blobs.get(id).await
    }

    /// Executes a structured administrative [`ControlRequest`] over the Control Plane.
    pub async fn handle_control(
        &self,
        token: &str,
        req: ControlRequest,
    ) -> Result<ControlResponse> {
        self.require_control(token)?;
        match self.dispatch_control_op(&req.op, req.payload).await {
            Ok(payload) => Ok(ControlResponse { ok: true, payload }),
            Err(err) => Ok(ControlResponse {
                ok: false,
                payload: json!({
                    "code": err.code(),
                    "message": err.to_string(),
                    "retryable": err.is_retryable(),
                }),
            }),
        }
    }

    fn require_control(&self, token: &str) -> Result<TokenPolicy> {
        let policy = self.authenticate(token)?;
        if !policy.allow_control {
            return Err(KernelError::Unauthorized(format!(
                "token for '{}' lacks control-plane permission",
                policy.source_id
            )));
        }
        Ok(policy)
    }

    async fn dispatch_control_op(&self, op: &str, payload: Value) -> Result<Value> {
        match op {
            "status" => Ok(json!({
                "metrics": self.metrics.snapshot(),
                "active_sources": self.active_sources().as_ref(),
                "active_jobs": self.workers.active_jobs().as_ref(),
                "capabilities": self.capabilities.snapshot().as_ref(),
                "models": self.oracle.models(),
            })),
            "metrics.series" => self.control_metrics_series(&payload).await,
            "usage.summary" => self.control_usage_summary(&payload).await,
            "trace.list" => self.control_trace_list(&payload).await,
            "blob.head" => {
                let id = BlobId::new(required_str(&payload, "id")?)?;
                let meta = self.blobs.head(&id).await?;
                Ok(json!({ "blob": meta }))
            }
            "state.get" => {
                let key = required_str(&payload, "key")?;
                let value = self.state.get(key).await?;
                Ok(json!({ "key": key, "value": value }))
            }
            "state.set" => {
                let key = required_str(&payload, "key")?;
                let value = payload
                    .get("value")
                    .cloned()
                    .ok_or_else(|| KernelError::InvalidArgument("missing 'value'".to_owned()))?;
                self.state.set(key, value).await?;
                Ok(json!({ "updated": key }))
            }
            "state.cas" => {
                let key = required_str(&payload, "key")?;
                let expected = payload.get("expected");
                let next = payload
                    .get("next")
                    .cloned()
                    .ok_or_else(|| KernelError::InvalidArgument("missing 'next'".to_owned()))?;
                let applied = self.state.compare_and_set(key, expected, next).await?;
                Ok(json!({ "key": key, "applied": applied }))
            }
            "state.delete" => {
                let key = required_str(&payload, "key")?;
                self.state.delete(key).await?;
                Ok(json!({ "deleted": key }))
            }
            "state.scan" => {
                let prefix = payload.get("prefix").and_then(Value::as_str).unwrap_or("");
                let limit = payload
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(100)
                    .clamp(1, 1000);
                let entries: Vec<Value> = self
                    .state
                    .scan(prefix, limit)
                    .await?
                    .into_iter()
                    .map(|(k, v)| json!({ "key": k, "value": v }))
                    .collect();
                Ok(json!({ "entries": entries }))
            }
            "job.list" => Ok(json!({ "jobs": self.workers.active_jobs().as_ref() })),
            "job.dispatch" => self.control_job_dispatch(payload).await,
            "job.steer" => {
                let job_id = JobId::new(required_str(&payload, "job_id")?)?;
                let instruction = required_str(&payload, "instruction")?.to_owned();
                self.workers.steer(&job_id, instruction)?;
                Ok(json!({ "job_id": job_id, "status": "steered" }))
            }
            "job.cancel" => {
                let job_id = JobId::new(required_str(&payload, "job_id")?)?;
                self.workers.cancel(&job_id)?;
                Ok(json!({ "job_id": job_id, "status": "cancelling" }))
            }
            "job.events" => self.control_job_events(&payload).await,
            other => Err(KernelError::InvalidArgument(format!(
                "unknown control operation '{other}'"
            ))),
        }
    }

    async fn control_metrics_series(&self, payload: &Value) -> Result<Value> {
        let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
        let end_ms = payload
            .get("end_ms")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(288)
            .clamp(1, 10_000);
        let points = self
            .telemetry
            .query_metrics(start_ms, end_ms, limit)
            .await?;
        Ok(json!({ "points": points, "latest": self.metrics.snapshot() }))
    }

    async fn control_usage_summary(&self, payload: &Value) -> Result<Value> {
        let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
        let end_ms = payload
            .get("end_ms")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        let caller_prefix = payload.get("caller_prefix").and_then(Value::as_str);
        let summary = self
            .telemetry
            .summarize_usage(start_ms, end_ms, caller_prefix)
            .await?;
        Ok(json!({ "summary": summary }))
    }

    async fn control_trace_list(&self, payload: &Value) -> Result<Value> {
        let start_ms = payload.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
        let end_ms = payload
            .get("end_ms")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        let kind_prefix = payload.get("kind_prefix").and_then(Value::as_str);
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(100)
            .clamp(1, 1_000);
        let traces = self
            .telemetry
            .query_traces(start_ms, end_ms, kind_prefix, limit)
            .await?;
        Ok(json!({ "traces": traces }))
    }

    async fn control_job_events(&self, payload: &Value) -> Result<Value> {
        let job_id = required_str(payload, "job_id")?;
        let since_id = payload.get("since_id").and_then(Value::as_u64).unwrap_or(0);
        let limit = payload
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(self.max_sync_batch)
            .clamp(1, self.max_sync_batch);
        let events = self
            .events
            .list_since(Timeline::Job(job_id), since_id, limit)
            .await?;
        Ok(json!({ "job_id": job_id, "events": events }))
    }

    async fn control_job_dispatch(&self, payload: Value) -> Result<Value> {
        let kind_val = payload
            .get("kind")
            .cloned()
            .ok_or_else(|| KernelError::InvalidArgument("missing 'kind'".to_owned()))?;
        let kind: JobKind = serde_json::from_value(kind_val)
            .map_err(|e| KernelError::InvalidArgument(format!("invalid 'kind': {e}")))?;

        let source = match payload.get("source") {
            Some(Value::Null) | None => None,
            Some(v) => Some(
                serde_json::from_value::<Source>(v.clone())
                    .map_err(|e| KernelError::InvalidArgument(format!("invalid 'source': {e}")))?,
            ),
        };
        let target = match payload.get("target") {
            Some(Value::Null) | None => None,
            Some(Value::String(s)) => Some(SourceId::new(s)?),
            _ => {
                return Err(KernelError::InvalidArgument(
                    "'target' must be a string".to_owned(),
                ));
            }
        };

        let job = self.workers.dispatch(kind, source, target).await?;
        Ok(json!({ "job": job }))
    }
}

fn required_str<'a>(payload: &'a Value, field: &str) -> Result<&'a str> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| KernelError::InvalidArgument(format!("missing non-empty string '{field}'")))
}
