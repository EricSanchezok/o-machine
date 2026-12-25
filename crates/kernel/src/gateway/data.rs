// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Data Plane session lifecycle ([`DataSession`]), authoritative `Source` + `label` binding,
//! crash-durable `Timeline::Channel` ingestion with strict causal `Ack`-before-`Event` ordering,
//! and orthogonal `StreamFrame` live-mind broadcasting.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::hash::BuildHasher as _;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use proto::capability::{
    KERNEL_CAPABILITY_PATCH_BOT, KERNEL_CAPABILITY_SEND, KERNEL_CAPABILITY_SPAWN,
    KERNEL_CAPABILITY_TALK,
};
use proto::control::{EventAppendRequest, EventAppendRole};
use proto::event::{
    AssistantTurn, Event, EventKind, EventStream, Part, Priority, Source, StreamFrame,
};
use proto::hook::BeforeInputPayload;
use proto::signal::Signal;
use proto::wire::{DataClientFrame, DataServerFrame};
use proto::{Actor, PresentationFormats, SourceId, Value};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::cancel::CancelToken;
use crate::error::{KernelError, Result};
use crate::foreground::{ForegroundDataPlane, ForegroundTurnGuard};
use crate::gateway::Gateway;
use crate::hook::run_before_input;
use crate::runtime::{
    Envelope, format_channel_source_header, format_recorded_source_header, prepend_attribution,
    validate_message_parts,
};
use crate::store::{
    AppendOutcome, NewEvent, PENDING_CHANNEL_PREFIX, Timeline, append_pinned_event,
    channel_input_idempotency_key, pending_channel_key, pin_event_blobs, validate_channel_reply_to,
};

/// Outbound queue slots reserved strictly for reliable frames (`Ack`, `Event`, `Sync`, `CapabilityCall`, `CapabilityResult`, `Error`, `End`).
const RESERVED_RELIABLE_SLOTS: usize = 32;

/// Data telemetry fans out across channels before actions commit. Only the destination
/// message may deliver a presentation. Internal observers still receive the original frame.
fn channel_telemetry(frame: &StreamFrame) -> Cow<'_, StreamFrame> {
    match frame {
        StreamFrame::CapabilityCall {
            name,
            args: Value::Object(args),
            ..
        } if matches!(
            name.as_str(),
            KERNEL_CAPABILITY_SEND
                | KERNEL_CAPABILITY_TALK
                | KERNEL_CAPABILITY_SPAWN
                | KERNEL_CAPABILITY_PATCH_BOT
        ) && args.contains_key("presentation") =>
        {
            let mut sanitized = frame.clone();
            if let StreamFrame::CapabilityCall {
                args: Value::Object(args),
                ..
            } = &mut sanitized
            {
                args.remove("presentation");
            }
            Cow::Owned(sanitized)
        }
        StreamFrame::CapabilityResult { parts, .. } if parts.iter().any(Part::is_presentation) => {
            let mut sanitized = frame.clone();
            if let StreamFrame::CapabilityResult { parts, .. } = &mut sanitized {
                parts.retain(|part| !part.is_presentation());
            }
            Cow::Owned(sanitized)
        }
        _ => Cow::Borrowed(frame),
    }
}

fn event_may_pin(event: &NewEvent) -> bool {
    event
        .kind
        .message_parts()
        .iter()
        .any(|part| matches!(part, Part::Blob { .. }) || part.is_presentation())
}

/// Reserved `Source.meta` key owned exclusively by the server's `TokenPolicy.label`.
pub(super) const RESERVED_SOURCE_LABEL_KEY: &str = "label";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingChannelInput {
    event_id: u64,
    source: Source,
    parts: Vec<Part>,
    priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<u64>,
    enqueued: bool,
}

struct DataSessionEntry {
    token_id: String,
    presentation_formats: Arc<PresentationFormats>,
    source: Source,
    tx: mpsc::Sender<DataServerFrame>,
    revoked: CancelToken,
}

#[derive(Default)]
pub(super) struct DataPlaneState {
    sessions: BTreeMap<u64, DataSessionEntry>,
    active_sources: Arc<[Source]>,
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
pub struct DataSession {
    gateway: Arc<Gateway>,
    session_id: u64,
    source: Source,
    tx: mpsc::Sender<DataServerFrame>,
    revoked: CancelToken,
    allows_presentations: bool,
    presentation_formats: Arc<PresentationFormats>,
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

    /// Authenticated [`Source`] bound to this session (including server-authoritative `meta["label"]`).
    #[inline]
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Authenticated [`SourceId`] bound to this session.
    #[inline]
    pub fn source_id(&self) -> &SourceId {
        &self.source.id
    }

    /// Cancellation token fired immediately if the bearer token authenticating this session is revoked.
    #[inline]
    pub fn revoked_token(&self) -> &CancelToken {
        &self.revoked
    }

    /// Explicitly closes and unregisters this Data Plane session.
    pub fn disconnect(mut self) {
        self.closed = true;
        self.gateway.remove_data_session(self.session_id);
    }

    fn send_reliable(&self, frame: DataServerFrame) {
        if let Err(err) = self.tx.try_send(frame) {
            tracing::warn!(
                session_id = self.session_id,
                source_id = %self.source.id,
                error = %err,
                "dropping reliable data-plane frame on saturated or closed session"
            );
        }
    }
}

impl Drop for DataSession {
    fn drop(&mut self) {
        if !self.closed {
            self.gateway.remove_data_session(self.session_id);
        }
    }
}

pub(super) struct ActiveForegroundTurn {
    trigger_sources: Vec<Option<SourceId>>,
    abort: CancelToken,
}

impl ActiveForegroundTurn {
    fn includes_source(&self, source_id: &SourceId) -> bool {
        self.trigger_sources
            .iter()
            .any(|src| src.as_ref() == Some(source_id))
    }

    fn is_exclusively_owned_by(&self, source_id: &SourceId) -> bool {
        !self.trigger_sources.is_empty()
            && self
                .trigger_sources
                .iter()
                .all(|src| src.as_ref() == Some(source_id))
    }
}

/// RAII guard unregistering one active Foreground trajectory's `turn_abort` token from [`Gateway`].
pub(crate) struct ActiveForegroundGuard {
    turns: Arc<Mutex<BTreeMap<u64, ActiveForegroundTurn>>>,
    turn_id: u64,
}

impl Drop for ActiveForegroundGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.turns.lock() {
            map.remove(&self.turn_id);
        }
    }
}

impl ForegroundDataPlane for Gateway {
    fn register_foreground_turn(
        &self,
        turn_id: u64,
        turn_abort: CancelToken,
        trigger_sources: Vec<Option<SourceId>>,
    ) -> ForegroundTurnGuard {
        let guard = Self::register_foreground_turn(self, turn_id, turn_abort, trigger_sources);
        ForegroundTurnGuard::new(move || drop(guard))
    }

    fn add_foreground_turn_sources(&self, turn_id: u64, sources: &[Option<SourceId>]) {
        Self::add_foreground_turn_sources(self, turn_id, sources);
    }

    fn broadcast_stream(&self, turn_id: u64, frame: &StreamFrame) {
        Self::broadcast_stream(self, turn_id, frame);
    }

    fn active_sources(&self) -> Arc<[Source]> {
        Self::active_sources(self)
    }
}

impl Gateway {
    /// Returns an `O(1)` snapshot of currently connected Data Plane sources.
    pub fn active_sources(&self) -> Arc<[Source]> {
        Arc::clone(
            &self
                .data_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_sources,
        )
    }

    /// Registers an active Foreground trajectory's `turn_abort` token keyed by `turn_id` alongside
    /// its triggering source IDs so operator `Cancel` targets matching turns (with full-abort
    /// fallback when none match) while extension `timeline.cancel` only aborts turns exclusively
    /// owned by that extension.
    pub(crate) fn register_foreground_turn(
        &self,
        turn_id: u64,
        turn_abort: CancelToken,
        trigger_sources: Vec<Option<SourceId>>,
    ) -> ActiveForegroundGuard {
        {
            let mut map = self
                .active_foreground_turns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(
                turn_id,
                ActiveForegroundTurn {
                    trigger_sources,
                    abort: turn_abort,
                },
            );
        }
        ActiveForegroundGuard {
            turns: Arc::clone(&self.active_foreground_turns),
            turn_id,
        }
    }

    /// Appends newly coalesced triggering sources onto an active Foreground turn.
    pub(crate) fn add_foreground_turn_sources(&self, turn_id: u64, sources: &[Option<SourceId>]) {
        let mut map = self
            .active_foreground_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = map.get_mut(&turn_id) {
            entry.trigger_sources.extend(sources.iter().cloned());
        }
    }

    /// Authenticates and opens a bounded Data Plane session for `source`, authoritatively enforcing
    /// `TokenPolicy.label` onto `source.meta["label"]`.
    pub fn connect_data(
        self: &Arc<Self>,
        token: &str,
        source: Source,
    ) -> Result<(DataSession, mpsc::Receiver<DataServerFrame>)> {
        self.connect_data_with_formats(token, source, PresentationFormats::default())
    }

    /// Bind formats to the authenticated session, never to the shared channel or token.
    pub fn connect_data_with_formats(
        self: &Arc<Self>,
        token: &str,
        mut source: Source,
        formats: PresentationFormats,
    ) -> Result<(DataSession, mpsc::Receiver<DataServerFrame>)> {
        let auth = self
            .tokens
            .authenticate_with_revocation(token, self.clock.now_ms())?;
        let token_id = auth.id;
        let policy = auth.policy;
        if !policy.planes.data {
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

        let allows_presentations = policy.allows_presentations();
        let presentation_formats = Arc::new(if allows_presentations {
            formats
        } else {
            PresentationFormats::default()
        });
        match policy.label {
            Some(label) => {
                source
                    .meta
                    .insert(RESERVED_SOURCE_LABEL_KEY.to_owned(), Value::String(label));
            }
            None => {
                source.meta.remove(RESERVED_SOURCE_LABEL_KEY);
            }
        }

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let total_cap = self
            .session_stream_capacity
            .saturating_add(RESERVED_RELIABLE_SLOTS);
        let (tx, rx) = mpsc::channel(total_cap);
        // Derive from the backing token's live revocation handle so any concurrent revocation,
        // replacement, or expiry purge closes this session even if it lands before lock acquisition.
        let revoked = auth.revoked.child();

        {
            let mut state = self
                .data_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if auth.revoked.is_cancelled() {
                return Err(KernelError::Unauthorized(
                    "bearer token has been revoked or expired".to_owned(),
                ));
            }
            state.sessions.insert(
                session_id,
                DataSessionEntry {
                    token_id,
                    presentation_formats: Arc::clone(&presentation_formats),
                    source: source.clone(),
                    tx: tx.clone(),
                    revoked: revoked.clone(),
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
                revoked,
                allows_presentations,
                presentation_formats,
                closed: false,
            },
            rx,
        ))
    }

    pub(super) fn disconnect_data_sessions_for_token(&self, token_id: &str) -> usize {
        let evicted: Vec<CancelToken> = {
            let mut state = self
                .data_plane
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut revoked_tokens = Vec::new();
            state.sessions.retain(|_, entry| {
                if entry.token_id == token_id {
                    revoked_tokens.push(entry.revoked.clone());
                    false
                } else {
                    true
                }
            });
            if !revoked_tokens.is_empty() {
                state.rebuild_active_sources();
                self.metrics.set_active_data_sessions(state.sessions.len());
            }
            revoked_tokens
        };
        let count = evicted.len();
        for token in evicted {
            token.cancel();
        }
        count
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

    /// Broadcasts an ephemeral [`StreamFrame`] live-mind telemetry slice to connected subscribers.
    pub(crate) fn broadcast_stream(&self, turn_id: u64, frame: &StreamFrame) {
        self.signals.publish_stream_with(|| Signal::Stream {
            actor: Actor::Foreground,
            turn_id,
            frame: frame.clone(),
        });
        let is_transient = frame.is_transient();
        let senders: Vec<mpsc::Sender<DataServerFrame>> = {
            let state = self
                .data_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.sessions.values().map(|e| e.tx.clone()).collect()
        };

        if senders.is_empty() {
            return;
        }
        let telemetry = channel_telemetry(frame);
        for tx in senders {
            if is_transient && tx.capacity() <= RESERVED_RELIABLE_SLOTS {
                self.metrics.inc_dropped_stream_frames();
                continue;
            }
            let msg = DataServerFrame::Stream {
                turn_id,
                frame: telemetry.as_ref().clone(),
            };
            if matches!(tx.try_send(msg), Err(TrySendError::Full(_))) {
                self.metrics.inc_dropped_stream_frames();
            }
        }
    }

    /// Delivers a persisted `Timeline::Channel` event point-to-point to all sessions matching its channel `SourceId`.
    pub(crate) fn push_channel_event(&self, event: &Event) -> usize {
        self.push_channel_event_with_standalone(event, false)
    }

    fn push_channel_event_with_standalone(&self, event: &Event, standalone: bool) -> usize {
        self.signals.publish_fact_with(|| Signal::EventAppended {
            event: event.clone(),
            standalone,
        });
        let EventStream::Channel(ref target_id) = event.stream else {
            return 0;
        };
        let recipients: Vec<_> = {
            let state = self
                .data_plane
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .sessions
                .values()
                .filter(|entry| &entry.source.id == target_id)
                .map(|entry| (entry.tx.clone(), Arc::clone(&entry.presentation_formats)))
                .collect()
        };

        let mut delivered = 0_usize;
        for (tx, formats) in recipients {
            let mut copy = event.clone();
            formats.project_event(&mut copy);
            if tx.try_send(DataServerFrame::Event { event: copy }).is_ok() {
                delivered += 1;
            }
        }
        delivered
    }

    /// Submits an external or in-process peripheral trigger (`cron`, `webhook`, `sensor`)
    /// onto `Timeline::Channel(source.id)` and enqueues it into Foreground's `PriorityInbox`.
    pub async fn submit_trigger(
        &self,
        priority: Priority,
        source: Source,
        parts: Vec<Part>,
        reply_to: Option<u64>,
        idempotency_key: Option<String>,
    ) -> Result<AppendOutcome> {
        self.submit_channel_input(priority, source, parts, reply_to, idempotency_key, None)
            .await
    }

    /// Serialize same-key Channel admission across Data, triggers, and standalone appends. Fixed
    /// stripes bound memory independently of untrusted keys. The store still decides the winning event.
    async fn append_channel_event(&self, event: NewEvent) -> Result<AppendOutcome> {
        let _guard = if let Some(key) = &event.idempotency_key {
            let hash = self.input_key_hasher.hash_one((&event.stream, key));
            let index = usize::from(hash.to_le_bytes()[0]) % self.input_key_locks.len();
            let guard = self.input_key_locks[index].lock().await;
            // A replay can supply different resources. Never pin the losing payload.
            if event_may_pin(&event)
                && self
                    .events
                    .contains_idempotency_key(Timeline::from(&event.stream), key)
                    .await?
            {
                return self.events.append(event).await;
            }
            Some(guard)
        } else {
            None
        };
        append_pinned_event(self.events.as_ref(), self.blobs.as_ref(), event).await
    }

    /// Serializes passive `Timeline::Foreground` appends under `foreground_tape_lock` without
    /// acquiring `input_key_locks`, keeping non-idempotent blob I/O outside the tape lock.
    async fn append_foreground_event(
        &self,
        draft: NewEvent,
        cancel: &CancelToken,
    ) -> Result<AppendOutcome> {
        if draft.idempotency_key.is_none() {
            if cancel.is_cancelled() {
                return Err(KernelError::Cancelled);
            }
            pin_event_blobs(self.blobs.as_ref(), &draft).await?;
            let _tape_guard = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(KernelError::Cancelled),
                guard = self.foreground_tape_lock.lock() => guard,
            };
            return self.events.append(draft).await;
        }

        let _tape_guard = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(KernelError::Cancelled),
            guard = self.foreground_tape_lock.lock() => guard,
        };
        let is_duplicate = if let Some(key) = &draft.idempotency_key
            && event_may_pin(&draft)
        {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(KernelError::Cancelled),
                res = self.events.contains_idempotency_key(Timeline::Foreground, key) => res?,
            }
        } else {
            false
        };
        if is_duplicate {
            self.events.append(draft).await
        } else {
            append_pinned_event(self.events.as_ref(), self.blobs.as_ref(), draft).await
        }
    }

    /// Passively appends one immutable event onto `Timeline::Channel` or `Timeline::Foreground`
    /// without running `BeforeInput` hooks or waking `TrajectoryCoordinator`.
    ///
    /// - `Channel(source_id)`: accepts `User` (`interrupted == false`) and `Assistant` (with
    ///   optional `interrupted: true`), pins blobs, commits atomically, and pushes live
    ///   `DataServerFrame::Event` + `Signal::EventAppended { standalone: true }` when newly created.
    /// - `Foreground`: accepts strictly `User` (`interrupted == false`), stamps an unforgeable
    ///   `[source: <id> (<kind>, recorded)]` header, namespaces optional `idempotency_key` by
    ///   `source.id`, serializes behind `foreground_tape_lock` at Turn boundaries (never tearing
    ///   active `(Assistant(calls), CapabilityResult)` pairs), and emits
    ///   `Signal::EventAppended { standalone: true }` when newly created.
    pub async fn append_event(
        &self,
        stream: EventStream,
        req: EventAppendRequest,
        source: Source,
        cancel: &CancelToken,
    ) -> Result<AppendOutcome> {
        validate_message_parts(&req.parts)?;
        let idempotency_key = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        match stream {
            EventStream::Channel(channel_id) => {
                let kind = match req.role {
                    EventAppendRole::User => {
                        if req.interrupted {
                            return Err(KernelError::InvalidArgument(
                                "'interrupted' is only valid for 'assistant' role events"
                                    .to_owned(),
                            ));
                        }
                        EventKind::User { parts: req.parts }
                    }
                    EventAppendRole::Assistant => EventKind::Assistant(AssistantTurn {
                        parts: req.parts,
                        reasoning: Vec::new(),
                        calls: Vec::new(),
                    }),
                };
                let reply_to =
                    validate_channel_reply_to(self.events.as_ref(), &channel_id, req.reply_to)
                        .await?;
                let draft = NewEvent {
                    stream: EventStream::Channel(channel_id),
                    source: Some(source),
                    kind,
                    interrupted: req.interrupted,
                    idempotency_key,
                    reply_to,
                };
                let outcome = self.append_channel_event(draft).await?;
                if let AppendOutcome::Created(event) = &outcome {
                    let _ = self.push_channel_event_with_standalone(event, true);
                }
                Ok(outcome)
            }
            EventStream::Foreground => {
                if req.role != EventAppendRole::User {
                    return Err(KernelError::InvalidArgument(
                        "timeline 'foreground' only accepts external 'user' fact entries; record assistant replies on 'channel:<source_id>' or summarize the completed exchange as a 'user' entry".to_owned(),
                    ));
                }
                if req.interrupted {
                    return Err(KernelError::InvalidArgument(
                        "'interrupted' is not valid on 'foreground' external fact entries"
                            .to_owned(),
                    ));
                }
                if req.reply_to.is_some() {
                    return Err(KernelError::InvalidArgument(
                        "'reply_to' is only valid on 'channel:<source_id>' timelines".to_owned(),
                    ));
                }

                let header = format_recorded_source_header(&source);
                let kind = EventKind::User {
                    parts: prepend_attribution(&header, req.parts),
                };
                let scoped_key = idempotency_key
                    .map(|key| format!("{}:{}:{key}", source.id.as_str().len(), source.id));
                let draft = NewEvent::foreground(Some(source), kind, false)
                    .with_idempotency_key(scoped_key);
                let outcome = self.append_foreground_event(draft, cancel).await?;
                if let AppendOutcome::Created(event) = &outcome {
                    self.signals.publish_fact_with(|| Signal::EventAppended {
                        event: event.clone(),
                        standalone: true,
                    });
                }
                Ok(outcome)
            }
            EventStream::Bot(bot_id) => Err(KernelError::InvalidArgument(format!(
                "event.append does not target private bot timeline 'bot:{bot_id}' (use 'bot.talk' to message a Bot)"
            ))),
        }
    }

    async fn run_channel_before_input(
        &self,
        mut source: Source,
        parts: Vec<Part>,
        priority: Priority,
        reply_to: Option<u64>,
    ) -> Result<(Source, Vec<Part>, Priority)> {
        let original_label = source.meta.get(RESERVED_SOURCE_LABEL_KEY).cloned();
        let hook_meta = source.meta.clone();
        let hooked = run_before_input(
            self.hooks.as_ref(),
            BeforeInputPayload {
                source: source.clone(),
                parts,
                priority,
                reply_to,
                meta: hook_meta,
            },
            &CancelToken::new(),
            self.telemetry.as_ref(),
            self.clock.as_ref(),
        )
        .await?;
        source.meta = hooked.meta;
        match original_label {
            Some(label) => {
                source
                    .meta
                    .insert(RESERVED_SOURCE_LABEL_KEY.to_owned(), label);
            }
            None => {
                source.meta.remove(RESERVED_SOURCE_LABEL_KEY);
            }
        }
        Ok((source, hooked.parts, hooked.priority))
    }

    async fn submit_channel_input(
        &self,
        priority: Priority,
        source: Source,
        parts: Vec<Part>,
        reply_to: Option<u64>,
        idempotency_key: Option<String>,
        ack_session: Option<(&DataSession, String)>,
    ) -> Result<AppendOutcome> {
        let reply_to =
            validate_channel_reply_to(self.events.as_ref(), &source.id, reply_to).await?;
        let (source, parts, priority) = self
            .run_channel_before_input(source, parts, priority, reply_to)
            .await?;

        validate_message_parts(&parts)?;
        if priority != Priority::Urgent && self.foreground_inbox.is_saturated() {
            return Err(KernelError::InboxSaturated {
                max_depth: self.foreground_inbox.max_depth(),
            });
        }

        let kind = EventKind::User {
            parts: parts.clone(),
        };
        let draft = NewEvent::channel(
            source.id.clone(),
            Some(source.clone()),
            kind,
            idempotency_key,
        )
        .with_reply_to(reply_to);
        let outcome = self.append_channel_event(draft).await?;

        let should_push_event = match &outcome {
            AppendOutcome::Created(event) => {
                let pending = PendingChannelInput {
                    event_id: event.id,
                    source,
                    parts,
                    priority,
                    reply_to,
                    enqueued: true,
                };
                self.state
                    .set_typed(&pending_channel_key(event.id), &pending)
                    .await?;
                self.enqueue_pending_channel_event(event, pending).await?;
                true
            }
            AppendOutcome::Duplicate(event) => {
                let pending_key = pending_channel_key(event.id);
                if let Some(pending) = self
                    .state
                    .get_typed::<PendingChannelInput>(&pending_key)
                    .await?
                    && !pending.enqueued
                {
                    let mut claimed = pending.clone();
                    claimed.enqueued = true;
                    if self
                        .state
                        .compare_and_set_typed(&pending_key, Some(&pending), &claimed)
                        .await?
                    {
                        self.enqueue_pending_channel_event(event, claimed).await?;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };

        // Causally send `Ack` to the submitting session strictly BEFORE broadcasting the persisted
        // `User` `Event` so sending clients can deterministically suppress self-echoes.
        if let Some((session, ack_key)) = ack_session {
            session.send_reliable(DataServerFrame::Ack {
                idempotency_key: ack_key,
                event_id: outcome.event().id,
            });
        }
        if should_push_event {
            self.push_channel_event(outcome.event());
        }
        Ok(outcome)
    }

    async fn enqueue_pending_channel_event(
        &self,
        event: &Event,
        mut pending: PendingChannelInput,
    ) -> Result<()> {
        let pending_key = pending_channel_key(event.id);
        let header = format_channel_source_header(&pending.source, event.id, pending.reply_to);
        let envelope = Envelope {
            source: Some(pending.source.clone()),
            parts: prepend_attribution(&header, pending.parts.clone()),
            priority: pending.priority,
            channel_event_id: Some(event.id),
            idempotency_key: None,
            hop: 0,
        };
        if let Err(err) = self.foreground_inbox.deliver(envelope) {
            pending.enqueued = false;
            let _ = self.state.set_typed(&pending_key, &pending).await;
            return Err(err);
        }
        Ok(())
    }

    /// Processes a [`DataClientFrame`] received over an authenticated [`DataSession`].
    pub async fn handle_data_frame(
        &self,
        session: &DataSession,
        frame: DataClientFrame,
    ) -> Result<()> {
        match frame {
            DataClientFrame::Sync { since_id, limit } => {
                let clamped = usize::try_from(limit)
                    .unwrap_or(self.max_sync_batch)
                    .clamp(1, self.max_sync_batch);
                let mut events = self
                    .events
                    .list_since(
                        Timeline::Channel(session.source_id().as_str()),
                        since_id,
                        clamped.saturating_add(1),
                    )
                    .await?;
                let has_more = events.len() > clamped;
                if has_more {
                    events.truncate(clamped);
                }
                for event in &mut events {
                    session.presentation_formats.project_event(event);
                }
                session.send_reliable(DataServerFrame::Sync { events, has_more });
                Ok(())
            }
            DataClientFrame::Send {
                idempotency_key,
                parts,
                priority,
                reply_to,
                meta,
            } => {
                if idempotency_key.trim().is_empty() {
                    return Err(KernelError::InvalidArgument(
                        "'idempotency_key' must not be empty".to_owned(),
                    ));
                }
                super::authorize_message_parts(&parts, session.allows_presentations)?;
                // Build authoritative Source from the authenticated session, allowing non-reserved
                // per-message routing metadata (e.g. `chat_id`, `thread_id`) while keeping
                // server-owned `label` immutable from `TokenPolicy`.
                let mut authoritative_source = session.source().clone();
                for (key, value) in meta {
                    if key != RESERVED_SOURCE_LABEL_KEY {
                        authoritative_source.meta.insert(key, value);
                    }
                }
                let _ = self
                    .submit_channel_input(
                        priority,
                        authoritative_source,
                        parts,
                        reply_to,
                        Some(idempotency_key.clone()),
                        Some((session, idempotency_key)),
                    )
                    .await?;
                Ok(())
            }
            DataClientFrame::Cancel => {
                self.cancel_source_and_abort_foreground(session.source_id(), None, false)
                    .await;
                Ok(())
            }
        }
    }

    pub(super) async fn recover_pending_channel_inputs(&self) -> Result<()> {
        let pending_rows = self.state.scan_all(PENDING_CHANNEL_PREFIX).await?;
        for (key, raw) in pending_rows {
            if let Ok(mut item) = serde_json::from_value::<PendingChannelInput>(raw) {
                if self
                    .events
                    .contains_idempotency_key(
                        Timeline::Foreground,
                        &channel_input_idempotency_key(item.event_id),
                    )
                    .await?
                {
                    let _ = self.state.delete(&key).await;
                    continue;
                }
                let header =
                    format_channel_source_header(&item.source, item.event_id, item.reply_to);
                let delivered = self.foreground_inbox.deliver(Envelope {
                    source: Some(item.source.clone()),
                    parts: prepend_attribution(&header, item.parts.clone()),
                    priority: item.priority,
                    channel_event_id: Some(item.event_id),
                    idempotency_key: None,
                    hop: 0,
                });
                if delivered.is_ok() && !item.enqueued {
                    item.enqueued = true;
                    let _ = self.state.set_typed(&key, &item).await;
                }
            } else {
                let _ = self.state.delete(&key).await;
            }
        }
        Ok(())
    }

    pub(super) async fn cancel_source_and_abort_foreground(
        &self,
        source_id: &SourceId,
        turn_id: Option<u64>,
        only_if_owned_by_source: bool,
    ) {
        if turn_id.is_none() {
            self.foreground_inbox.purge_source(source_id);

            if let Ok(rows) = self.state.scan_all(PENDING_CHANNEL_PREFIX).await {
                for (key, raw) in rows {
                    if let Ok(item) = serde_json::from_value::<PendingChannelInput>(raw)
                        && &item.source.id == source_id
                    {
                        let _ = self.state.delete(&key).await;
                    }
                }
            }
        }

        let tokens: Vec<CancelToken> = {
            let map = self
                .active_foreground_turns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(target_id) = turn_id {
                map.get(&target_id)
                    .filter(|active| {
                        !only_if_owned_by_source || active.is_exclusively_owned_by(source_id)
                    })
                    .map(|active| active.abort.clone())
                    .into_iter()
                    .collect()
            } else if only_if_owned_by_source {
                map.values()
                    .filter(|active| active.is_exclusively_owned_by(source_id))
                    .map(|active| active.abort.clone())
                    .collect()
            } else {
                let matching: Vec<CancelToken> = map
                    .values()
                    .filter(|active| active.includes_source(source_id))
                    .map(|active| active.abort.clone())
                    .collect();
                if matching.is_empty() {
                    map.values().map(|active| active.abort.clone()).collect()
                } else {
                    matching
                }
            }
        };
        for cancel in tokens {
            self.metrics.inc_preempted_steps();
            cancel.cancel();
        }
    }
}
