// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Transport-agnostic `Gateway` core enforcing SHA-256 constant-time token policies, `SourceId`
//! anti-spoofing, reserved-headroom point-to-point `ServerFrame` routing, and three-plane isolation.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::capability::CapabilitySpec;
use proto::event::{BlobData, Event, EventKind, Part, Source};
use proto::wire::{
    CapabilityInbound, CapabilityOutbound, ClientFrame, ControlRequest, ControlResponse,
    ServerFrame, StreamFrame,
};
use proto::{BlobId, SourceId};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::clock::Clock;
use crate::engine::auth::{TOKEN_STATE_PREFIX, TokenPolicy, TokenStore, sha256_digest};
use crate::engine::control::dispatch_control_op;
use crate::engine::queue::{Interrupt, InterruptKind, InterruptQueue, Priority};
use crate::error::{KernelError, Result, StoreErrorKind};
use crate::oracle::Oracle;
use crate::store::{
    AppendOutcome, BlobStore, EventStore, NewEvent, StateStore, Timeline, pin_event_blobs,
};
use crate::telemetry::{RuntimeMetrics, Telemetry};
use crate::worker::{CapabilityRegistry, CapabilitySession, WorkerPool};

/// Guaranteed outbound queue slots reserved strictly for authoritative control/fact frames
/// (`Ack`, `Event`, `Sync`, `StreamFrame::Error`, `StreamFrame::End`), preventing transient
/// `StreamFrame::{Text, Reasoning}` token bursts from dropping committed events or blocking `Cancel`.
const RESERVED_RELIABLE_SLOTS: usize = 32;

/// Bounded command channel depth per connected remote capability node.
const CAPABILITY_CHANNEL_CAPACITY: usize = 128;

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

    fn send_reliable(&self, frame: ServerFrame) {
        let _ = self.tx.try_send(frame);
    }
}

impl Drop for DataSession {
    fn drop(&mut self) {
        if !self.closed {
            self.gateway.remove_data_session(self.session_id);
        }
    }
}

pub(super) struct GatewayInit {
    pub(super) clock: Arc<dyn Clock>,
    pub(super) events: Arc<dyn EventStore>,
    pub(super) state: Arc<dyn StateStore>,
    pub(super) blobs: Arc<dyn BlobStore>,
    pub(super) oracle: Arc<dyn Oracle>,
    pub(super) telemetry: Arc<dyn Telemetry>,
    pub(super) metrics: Arc<RuntimeMetrics>,
    pub(super) capabilities: Arc<CapabilityRegistry>,
    pub(super) workers: Arc<WorkerPool>,
    pub(super) inbox: Arc<InterruptQueue>,
    pub(super) session_stream_capacity: usize,
    pub(super) max_sync_batch: usize,
    pub(super) ephemeral_blob_ttl: Duration,
}

/// Pure-Rust transport-agnostic gateway routing Data, Control, and Capability planes.
pub struct Gateway {
    pub(super) clock: Arc<dyn Clock>,
    pub(super) events: Arc<dyn EventStore>,
    pub(super) state: Arc<dyn StateStore>,
    pub(super) blobs: Arc<dyn BlobStore>,
    pub(super) oracle: Arc<dyn Oracle>,
    pub(super) telemetry: Arc<dyn Telemetry>,
    pub(super) metrics: Arc<RuntimeMetrics>,
    pub(super) capabilities: Arc<CapabilityRegistry>,
    pub(super) workers: Arc<WorkerPool>,
    inbox: Arc<InterruptQueue>,
    pub(super) tokens: TokenStore,
    data_plane: RwLock<DataPlaneState>,
    session_stream_capacity: usize,
    pub(super) max_sync_batch: usize,
    pub(super) ephemeral_blob_ttl: Duration,
    next_session_id: AtomicU64,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("active_sources", &self.active_sources().len())
            .field("session_stream_capacity", &self.session_stream_capacity)
            .field("max_sync_batch", &self.max_sync_batch)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// `StateStore` key prefix storing persisted bearer token digests (`kernel:auth:token:<id>`).
    pub const TOKEN_STATE_PREFIX: &'static str = TOKEN_STATE_PREFIX;

    pub(super) fn new(init: GatewayInit) -> Self {
        Self {
            clock: init.clock,
            events: init.events,
            state: init.state,
            blobs: init.blobs,
            oracle: init.oracle,
            telemetry: init.telemetry,
            metrics: init.metrics,
            capabilities: init.capabilities,
            workers: init.workers,
            inbox: init.inbox,
            tokens: TokenStore::new(),
            data_plane: RwLock::new(DataPlaneState::default()),
            session_stream_capacity: init.session_stream_capacity.max(1),
            max_sync_batch: init.max_sync_batch.max(1),
            ephemeral_blob_ttl: init.ephemeral_blob_ttl,
            next_session_id: AtomicU64::new(1),
        }
    }

    /// Installs or updates an in-memory bootstrap bearer token hashed via SHA-256.
    pub fn set_bootstrap_token(&self, token: impl AsRef<str>, policy: TokenPolicy) {
        self.tokens.set_memory_token(token.as_ref(), policy);
    }

    /// Revokes an in-memory bootstrap bearer token if present.
    pub fn revoke_bootstrap_token(&self, token: &str) -> bool {
        self.tokens.revoke_raw_token(token)
    }

    /// Persists a SHA-256-hashed bearer token under `id` in [`StateStore`] and activates it immediately.
    pub async fn put_token(&self, id: &str, token: &str, policy: TokenPolicy) -> Result<()> {
        if token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let digest = sha256_digest(token.as_bytes());
        self.tokens
            .put_persisted(self.state.as_ref(), id, digest, policy)
            .await
    }

    /// Revokes a persisted bearer token by `id` from [`StateStore`] and live memory.
    pub async fn revoke_token(&self, id: &str) -> Result<bool> {
        self.tokens.revoke_by_id(self.state.as_ref(), id).await
    }

    /// Reloads all persisted `kernel:auth:token:*` digests from [`StateStore`] into memory.
    pub async fn reload_tokens(&self) -> Result<usize> {
        self.tokens.reload_from_state(self.state.as_ref()).await
    }

    /// Validates `token` in constant time per stored digest and returns its [`TokenPolicy`].
    pub fn authenticate(&self, token: &str) -> Result<TokenPolicy> {
        self.tokens.authenticate(token)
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
        let total_cap = self
            .session_stream_capacity
            .saturating_add(RESERVED_RELIABLE_SLOTS);
        let (tx, rx) = mpsc::channel(total_cap);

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

    /// Pushes a [`StreamFrame`] point-to-point to all sessions matching `target`.
    ///
    /// Transient `Text`/`Reasoning` slices never encroach on `RESERVED_RELIABLE_SLOTS`, whereas
    /// terminal `Error`/`End` frames use the reserved headroom so clients never hang in a streaming state.
    pub(super) fn push_stream(&self, target: &SourceId, turn_id: u64, frame: &StreamFrame) {
        let is_transient = matches!(
            frame,
            StreamFrame::Text { .. } | StreamFrame::Reasoning { .. }
        );
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        for entry in state.sessions.values() {
            if &entry.source.id != target {
                continue;
            }
            if is_transient && entry.tx.capacity() <= RESERVED_RELIABLE_SLOTS {
                self.metrics.inc_dropped_stream_frames();
                continue;
            }
            if let Err(TrySendError::Full(_)) = entry.tx.try_send(ServerFrame::Stream {
                turn_id,
                frame: frame.clone(),
            }) && is_transient
            {
                self.metrics.inc_dropped_stream_frames();
            }
        }
    }

    /// Pushes an authoritative persisted main-timeline [`Event`] point-to-point to sessions
    /// matching `event.source`, returning the count of live sessions reached.
    pub(super) fn push_event(&self, event: &Event) -> usize {
        if event.job_id.is_some() {
            return 0;
        }
        let Some(source) = &event.source else {
            return 0;
        };
        let state = self
            .data_plane
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut delivered = 0;
        for entry in state.sessions.values() {
            if entry.source.id == source.id
                && entry
                    .tx
                    .try_send(ServerFrame::Event {
                        event: event.clone(),
                    })
                    .is_ok()
            {
                delivered += 1;
            }
        }
        delivered
    }

    /// Submits an external or peripheral input trigger (`cron`, `webhook`, `sensor`) through the
    /// bounded queue check + pin-before-append + idempotency + `InterruptQueue` pipeline.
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
        if self.inbox.is_saturated() {
            return Err(KernelError::Store {
                kind: StoreErrorKind::Unavailable,
                message: format!(
                    "interrupt queue saturated at max depth ({}); retry shortly",
                    self.inbox.max_depth()
                ),
            });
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

    /// Processes a [`ClientFrame`] received over an authenticated [`DataSession`] without blocking
    /// on slow outbound stream consumers.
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
                session.send_reliable(ServerFrame::Sync { events, has_more });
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
                session.send_reliable(ServerFrame::Ack {
                    idempotency_key,
                    event_id: outcome.event().id,
                });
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

        let (inbound_tx, inbound_rx) = mpsc::channel(CAPABILITY_CHANNEL_CAPACITY);
        let session = self
            .capabilities
            .register_remote(source, capabilities, &inbound_tx);
        Ok((session, inbound_rx))
    }

    /// Routes an incoming [`CapabilityOutbound`] frame for an active [`CapabilitySession`].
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
        match dispatch_control_op(self, &req.op, req.payload).await {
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
}
