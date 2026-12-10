// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Channel timeline ledger (`Timeline::Channel(source_id)`), optimistic `idempotency_key` send
//! reconciliation, live `StreamFrame` projection, and short-lived `blob.presign` URL caching.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use proto::control::{BlobDisposition, EventSearchRequest};
use proto::event::{BlobData, Event, EventKind, Part, Priority, StreamFrame};
use proto::wire::DataClientFrame;
use proto::{BlobId, Map};
use rand::RngExt as _;

use crate::contract::{
    AvatarCueKind, ChatHistoryInput, ChatMessage, ChatMessageRole, ChatPart, ChatSearchInput,
    ChatSearchResult, ChatSnapshot, ConnectionState, HomieEvent, SendMessageInput, StreamPreview,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::reducer::ForegroundActivity;
use crate::runtime::session::spawn_blob_hydration;

const DEFAULT_HISTORY_LIMIT: usize = 50;
const DEFAULT_SEARCH_LIMIT: usize = 25;

/// Minimum remaining lifetime (`30s`) before a cached presigned blob ticket is refreshed.
const PRESIGN_REFRESH_MARGIN_MS: i64 = 30_000;
/// Default TTL (`240s`, within server `1..=300s` bounds) requested for `blob.presign`.
pub const DEFAULT_PRESIGN_TTL_SECS: u64 = 240;

#[derive(Debug, Clone)]
struct CachedPresign {
    url: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct PendingSend {
    idempotency_key: String,
    acked_event_id: Option<u64>,
    message: ChatMessage,
}

/// In-memory projection of Homie's independent `Timeline::Channel(source_id)` ledger.
#[derive(Debug, Default)]
pub struct ChatState {
    committed: BTreeMap<u64, ChatMessage>,
    pending: Vec<PendingSend>,
    stream: StreamPreview,
    activity: ForegroundActivity,
    has_more_history: bool,
    last_seen_event_id: u64,
    presign_cache: HashMap<String, CachedPresign>,
}

impl ChatState {
    /// Clears all channel messages and stream state (e.g. when switching paired machines).
    pub fn reset(&mut self) {
        self.committed.clear();
        self.pending.clear();
        self.stream = StreamPreview::default();
        self.activity = ForegroundActivity::Idle;
        self.has_more_history = false;
        self.last_seen_event_id = 0;
        self.presign_cache.clear();
    }

    /// Returns the highest server-committed `Event::id` observed so far.
    #[inline]
    pub const fn last_seen_event_id(&self) -> u64 {
        self.last_seen_event_id
    }

    /// Returns the current Foreground streaming activity derived from `StreamFrame`s.
    #[inline]
    pub const fn activity(&self) -> ForegroundActivity {
        self.activity
    }

    /// Name of the capability/tool currently executing in the active Foreground stream, if any.
    #[inline]
    pub fn active_capability(&self) -> Option<&str> {
        self.stream.active_capability.as_deref()
    }

    /// Records a local optimistic user message prior to receiving `DataServerFrame::Ack`.
    pub fn record_pending(&mut self, idempotency_key: String, parts: Vec<ChatPart>) {
        let message = ChatMessage {
            id: idempotency_key.clone(),
            event_id: None,
            role: ChatMessageRole::User,
            parts,
            timestamp_ms: now_epoch_ms(),
            pending: true,
            interrupted: false,
        };
        self.pending.push(PendingSend {
            idempotency_key,
            acked_event_id: None,
            message,
        });
    }

    /// Removes an optimistic pending send when transport submission fails before reaching `oms`.
    pub fn rollback_pending(&mut self, idempotency_key: &str) {
        self.pending
            .retain(|p| p.idempotency_key != idempotency_key);
    }

    /// Reconciles `DataServerFrame::Ack { idempotency_key, event_id }`.
    pub fn apply_ack(&mut self, idempotency_key: &str, event_id: u64) {
        if self.committed.contains_key(&event_id) {
            self.pending
                .retain(|p| p.idempotency_key != idempotency_key);
            return;
        }
        if let Some(entry) = self
            .pending
            .iter_mut()
            .find(|p| p.idempotency_key == idempotency_key)
        {
            entry.acked_event_id = Some(event_id);
            entry.message.event_id = Some(event_id);
            entry.message.pending = false;
        }
    }

    /// Applies a paginated `Sync` or `events_before` batch, returning any newly encountered blob
    /// IDs that need presigned download URLs.
    pub fn ingest_events(
        &mut self,
        events: &[Event],
        update_has_more: Option<bool>,
    ) -> Vec<BlobId> {
        let mut uncached_blobs = Vec::new();
        for event in events {
            let needed = self.ingest_event(event);
            uncached_blobs.extend(needed);
        }
        if let Some(has_more) = update_has_more {
            self.has_more_history = has_more;
        }
        dedup_blob_ids(uncached_blobs)
    }

    /// Applies a single authoritative persisted channel [`Event`], reconciling any matching
    /// pending optimistic send and returning uncached [`BlobId`]s needing presigned URLs.
    pub fn ingest_event(&mut self, event: &Event) -> Vec<BlobId> {
        if event.id > self.last_seen_event_id {
            self.last_seen_event_id = event.id;
        }
        if let Some(ref key) = event.idempotency_key {
            self.pending
                .retain(|p| p.idempotency_key != *key && p.acked_event_id != Some(event.id));
        } else {
            self.pending.retain(|p| p.acked_event_id != Some(event.id));
        }

        let (msg, uncached_blobs) = self.project_event(event);
        self.committed.insert(event.id, msg);
        uncached_blobs
    }

    /// Applies an ephemeral live `DataServerFrame::Stream` slice.
    pub fn apply_stream_frame(&mut self, turn_id: u64, frame: &StreamFrame) {
        if self.stream.turn_id != Some(turn_id) {
            self.stream = StreamPreview {
                active: true,
                turn_id: Some(turn_id),
                reasoning_text: String::new(),
                text_preview: String::new(),
                active_capability: None,
                last_error: None,
            };
        }
        match frame {
            StreamFrame::Reasoning { text } => {
                self.stream.active = true;
                self.stream.reasoning_text.push_str(text);
                self.activity = ForegroundActivity::Reasoning;
            }
            StreamFrame::Text { text } => {
                self.stream.active = true;
                self.stream.text_preview.push_str(text);
                self.activity = ForegroundActivity::Speaking;
            }
            StreamFrame::CapabilityCall { name, .. } => {
                self.stream.active = true;
                self.stream.active_capability = Some(name.clone());
                self.activity = ForegroundActivity::Inspecting;
            }
            StreamFrame::CapabilityResult { .. } => {
                self.stream.active = true;
                self.stream.active_capability = None;
                self.activity = ForegroundActivity::Reasoning;
            }
            StreamFrame::Error { message, .. } => {
                self.stream.last_error = Some(message.clone());
            }
            StreamFrame::End { .. } => {
                self.clear_stream();
            }
        }
    }

    /// Optimistically activates the `Thinking` stream posture immediately after `send_message`
    /// succeeds so the Pet bubble displays the `思考中` capsule at `t = 0ms` before TTFT arrives.
    pub fn begin_pending_turn(&mut self) {
        if !self.stream.active {
            self.stream = StreamPreview {
                active: true,
                turn_id: None,
                reasoning_text: String::new(),
                text_preview: String::new(),
                active_capability: None,
                last_error: None,
            };
            self.activity = ForegroundActivity::Reasoning;
        }
    }

    /// Clears active streaming telemetry when a Foreground turn finishes or disconnects.
    pub fn clear_stream(&mut self) {
        self.stream = StreamPreview::default();
        self.activity = ForegroundActivity::Idle;
    }

    /// Records a newly minted presigned URL and patches any referencing messages in place.
    pub fn record_presigned_url(&mut self, blob_id: &str, url: &str, expires_at_ms: i64) {
        self.presign_cache.insert(
            blob_id.to_owned(),
            CachedPresign {
                url: url.to_owned(),
                expires_at_ms,
            },
        );
        for msg in self.committed.values_mut() {
            patch_message_presigned_url(msg, blob_id, url);
        }
        for pending in &mut self.pending {
            patch_message_presigned_url(&mut pending.message, blob_id, url);
        }
    }

    /// Projects a single server [`Event`] using the current presign cache (used by search results).
    pub fn project_event(&self, event: &Event) -> (ChatMessage, Vec<BlobId>) {
        let now_ms = now_epoch_ms();
        let (role, raw_parts) = match &event.kind {
            EventKind::User { parts } => (ChatMessageRole::User, parts.as_slice()),
            EventKind::Assistant(turn) => (ChatMessageRole::Assistant, turn.parts.as_slice()),
            EventKind::CapabilityResult { parts, .. } => {
                (ChatMessageRole::System, parts.as_slice())
            }
        };

        let mut parts = Vec::with_capacity(raw_parts.len());
        let mut uncached = Vec::new();
        for part in raw_parts {
            match part {
                Part::Text { text } => parts.push(ChatPart::Text { text: text.clone() }),
                Part::Blob { id, mime, name } => {
                    let cached_url = self
                        .presign_cache
                        .get(id.as_str())
                        .filter(|entry| entry.expires_at_ms - now_ms > PRESIGN_REFRESH_MARGIN_MS)
                        .map(|entry| entry.url.clone());
                    if cached_url.is_none() {
                        uncached.push(id.clone());
                    }
                    parts.push(ChatPart::Attachment {
                        blob_id: id.as_str().to_owned(),
                        mime: mime.clone(),
                        name: name.clone(),
                        presigned_url: cached_url,
                    });
                }
                Part::Data { kind, payload } => {
                    let rendered = serde_json::to_string_pretty(payload)
                        .unwrap_or_else(|_| payload.to_string());
                    parts.push(ChatPart::Text {
                        text: format!("```json\n// {kind}\n{rendered}\n```"),
                    });
                }
            }
        }

        let msg = ChatMessage {
            id: format!("ev_{}", event.id),
            event_id: Some(event.id),
            role,
            parts,
            timestamp_ms: event.created_at,
            pending: false,
            interrupted: event.interrupted,
        };
        (msg, uncached)
    }

    /// Builds an immutable UI-facing [`ChatSnapshot`].
    pub fn snapshot(&self) -> ChatSnapshot {
        let mut messages: Vec<ChatMessage> = self.committed.values().cloned().collect();
        for pending in &self.pending {
            if pending
                .acked_event_id
                .is_some_and(|id| self.committed.contains_key(&id))
            {
                continue;
            }
            messages.push(pending.message.clone());
        }
        let oldest_event_id = self.committed.keys().next().copied();
        ChatSnapshot {
            messages,
            stream: self.stream.clone(),
            has_more_history: self.has_more_history,
            oldest_event_id,
        }
    }
}

const MAX_BUBBLE_PREVIEW_CHARS: usize = 900;

/// Extracts a clean multi-paragraph Markdown preview snippet and truncation flag from an assistant
/// [`Event`] for a `PetBubble`.
///
/// Preserves paragraph rhythm up to 900 characters so 95% of everyday replies read completely right
/// inside the scrollable Pet bubble without forcing Box 2 (`panel`) open; sets `truncated = true`
/// when the full response exceeds the preview budget or contains fenced code blocks.
pub fn extract_bubble_preview(event: &Event) -> Option<(String, bool)> {
    let EventKind::Assistant(turn) = &event.kind else {
        return None;
    };
    let text = turn
        .parts
        .iter()
        .find_map(Part::as_text)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let has_code_fence = text.contains("```");

    let mut normalized_lines = Vec::new();
    let mut prev_blank = false;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim_end();
        if trimmed.trim().is_empty() {
            if !normalized_lines.is_empty() && !prev_blank {
                normalized_lines.push("");
                prev_blank = true;
            }
        } else {
            normalized_lines.push(trimmed);
            prev_blank = false;
        }
    }
    while normalized_lines.last().is_some_and(|line| line.is_empty()) {
        normalized_lines.pop();
    }
    let compact = normalized_lines.join("\n");
    if compact.is_empty() {
        return None;
    }
    let char_count = compact.chars().count();
    if char_count <= MAX_BUBBLE_PREVIEW_CHARS {
        Some((compact, has_code_fence))
    } else {
        let preview: String = compact.chars().take(MAX_BUBBLE_PREVIEW_CHARS - 1).collect();
        Some((format!("{preview}…"), true))
    }
}

/// Generates a collision-resistant client idempotency key for outbound messages.
pub fn generate_idempotency_key() -> String {
    let ts = now_epoch_ms();
    let suffix: u64 = rand::rng().random();
    format!("homie-{ts}-{suffix:016x}")
}

/// Detects MIME type from raw file bytes via `infer`, falling back to common text extensions.
pub fn detect_attachment_mime(path: &Path, bytes: &[u8]) -> String {
    if let Some(kind) = infer::get(bytes) {
        return kind.mime_type().to_owned();
    }
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("txt" | "log") => "text/plain; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json") => "application/json",
        Some("csv") => "text/csv; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "application/octet-stream",
    }
    .to_owned()
}

/// Joins a server origin (`https://host:port`) with a presigned relative `url_path` (`/?ticket=...`).
pub fn resolve_presigned_url(base_endpoint: &str, url_path: &str) -> String {
    let trimmed_base = base_endpoint.trim_end_matches('/');
    if url_path.starts_with('/') {
        format!("{trimmed_base}{url_path}")
    } else {
        format!("{trimmed_base}/{url_path}")
    }
}

fn patch_message_presigned_url(msg: &mut ChatMessage, blob_id: &str, url: &str) {
    for part in &mut msg.parts {
        if let ChatPart::Attachment {
            blob_id: id,
            presigned_url,
            ..
        } = part
            && id == blob_id
        {
            *presigned_url = Some(url.to_owned());
        }
    }
}

fn dedup_blob_ids(ids: Vec<BlobId>) -> Vec<BlobId> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.insert(id.as_str().to_owned()) {
            out.push(id);
        }
    }
    out
}

pub(crate) fn now_epoch_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_u128, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

impl HomieRuntime {
    /// Returns the current [`ChatSnapshot`].
    pub fn chat_snapshot(&self) -> ChatSnapshot {
        self.shared.read_state().chat.snapshot()
    }

    /// Uploads any attached local files via `BlobsApi::upload`, records an optimistic message,
    /// and transmits an idempotent `DataClientFrame::Send` frame over the Data Plane.
    pub async fn send_message(&self, input: &SendMessageInput) -> Result<ChatSnapshot> {
        let session = self.active_session()?;
        let connection = self.shared.read_state().connection;
        if connection != ConnectionState::Connected {
            tracing::warn!(
                ?connection,
                "homie chat send rejected: server not connected"
            );
            return Err(HomieError::NotConnected);
        }
        let trimmed_text = input.text.trim();
        if trimmed_text.is_empty() && input.attachment_paths.is_empty() {
            return Err(HomieError::InvalidArgument(
                "message must contain text or at least one attachment".to_owned(),
            ));
        }
        tracing::info!(
            text_len = trimmed_text.len(),
            attachments = input.attachment_paths.len(),
            urgent = input.urgent,
            "homie chat send submitted"
        );

        let mut proto_parts = Vec::new();
        let mut ui_parts = Vec::new();

        if !trimmed_text.is_empty() {
            proto_parts.push(Part::Text {
                text: input.text.clone(),
            });
            ui_parts.push(ChatPart::Text {
                text: input.text.clone(),
            });
        }

        self.upload_attachments(
            &session,
            &input.attachment_paths,
            &mut proto_parts,
            &mut ui_parts,
        )
        .await?;

        let idempotency_key = generate_idempotency_key();
        let (optimistic_snap, cleared_avatar) = {
            let mut guard = self.shared.write_state();
            guard.chat.record_pending(idempotency_key.clone(), ui_parts);
            let cleared = guard.bubble.take().is_some().then(|| guard.avatar_intent());
            (guard.chat.snapshot(), cleared)
        };
        self.shared.emit(HomieEvent::ChatChanged(optimistic_snap));
        if let Some(avatar_snap) = cleared_avatar {
            self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        }

        let priority = if input.urgent {
            Priority::Urgent
        } else {
            Priority::High
        };
        let frame = DataClientFrame::Send {
            idempotency_key: idempotency_key.clone(),
            parts: proto_parts,
            priority,
            meta: Map::new(),
        };
        if session.data_tx.send(frame).await.is_err() {
            let rolled_back = {
                let mut guard = self.shared.write_state();
                guard.chat.rollback_pending(&idempotency_key);
                guard.chat.snapshot()
            };
            self.shared.emit(HomieEvent::ChatChanged(rolled_back));
            return Err(HomieError::NotConnected);
        }

        let (chat_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            if guard.connection == ConnectionState::Connected {
                guard.chat.begin_pending_turn();
            }
            (guard.chat.snapshot(), guard.avatar_intent())
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap.clone()));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));

        Ok(chat_snap)
    }

    async fn upload_attachments(
        &self,
        session: &crate::runtime::session::ActiveSession,
        attachment_paths: &[String],
        proto_parts: &mut Vec<Part>,
        ui_parts: &mut Vec<ChatPart>,
    ) -> Result<()> {
        for raw_path in attachment_paths {
            let path = Path::new(raw_path);
            let raw_bytes = tokio::fs::read(path).await?;
            let mime = detect_attachment_mime(path, &raw_bytes);
            let name = path.file_name().and_then(|s| s.to_str()).map(str::to_owned);
            let receipt = session
                .client
                .blobs()
                .upload(BlobData::new(mime, name, Bytes::from(raw_bytes)))
                .await?;
            let presigned_url = match session
                .client
                .blobs()
                .presign(
                    &receipt.id,
                    Some(DEFAULT_PRESIGN_TTL_SECS),
                    BlobDisposition::Inline,
                )
                .await
            {
                Ok(ticket) => {
                    let full =
                        resolve_presigned_url(&session.client.active_endpoint(), &ticket.url_path);
                    self.shared.write_state().chat.record_presigned_url(
                        receipt.id.as_str(),
                        &full,
                        ticket.expires_at_ms,
                    );
                    Some(full)
                }
                Err(_) => None,
            };
            proto_parts.push(Part::Blob {
                id: receipt.id.clone(),
                mime: receipt.mime.clone(),
                name: receipt.name.clone(),
            });
            ui_parts.push(ChatPart::Attachment {
                blob_id: receipt.id.as_str().to_owned(),
                mime: receipt.mime,
                name: receipt.name,
                presigned_url,
            });
        }
        Ok(())
    }

    /// Cancels the active Foreground turn and purges queued inputs for Homie's channel.
    pub async fn cancel_turn(&self) -> Result<()> {
        let session = self.active_session()?;
        let _ = session.data_tx.send(DataClientFrame::Cancel).await;
        let _ = session.client.timeline().cancel(None).await?;
        let (chat_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            guard.chat.clear_stream();
            self.shared.record_cue(&mut guard, AvatarCueKind::Cancelled);
            (guard.chat.snapshot(), guard.avatar_intent())
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));
        Ok(())
    }

    /// Paginates older persisted `Timeline::Channel` messages strictly before `input.before_id`.
    pub async fn load_history(&self, input: &ChatHistoryInput) -> Result<ChatSnapshot> {
        let session = self.active_session()?;
        let timeline = format!("channel:{}", session.source_id);
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_HISTORY_LIMIT);
        let before = input
            .before_id
            .or_else(|| self.shared.read_state().chat.snapshot().oldest_event_id);

        let page = session
            .client
            .timeline()
            .events_before(&timeline, before, Some(limit))
            .await?;

        let (chat_snap, uncached) = {
            let mut guard = self.shared.write_state();
            let uncached = guard.chat.ingest_events(&page.events, Some(page.has_more));
            (guard.chat.snapshot(), uncached)
        };
        self.shared.emit(HomieEvent::ChatChanged(chat_snap.clone()));
        spawn_blob_hydration(
            Arc::clone(&self.shared),
            session.client,
            session.generation,
            uncached,
            session.cancel,
        );
        Ok(chat_snap)
    }

    /// Searches persisted messages across Homie's channel timeline via Control Plane `event.search`.
    pub async fn search_history(&self, input: &ChatSearchInput) -> Result<ChatSearchResult> {
        let session = self.active_session()?;
        let query = input.query.trim();
        if query.is_empty() {
            return Err(HomieError::InvalidArgument(
                "search query must not be empty".to_owned(),
            ));
        }
        let limit = input
            .limit
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_SEARCH_LIMIT);

        let req = EventSearchRequest {
            timeline: format!("channel:{}", session.source_id),
            query: Some(query.to_owned()),
            kinds: Vec::new(),
            since_ms: None,
            until_ms: None,
            before_id: None,
            limit: Some(limit),
        };
        let page = session.client.timeline().event_search(&req).await?;
        let next_before_id = page.events.first().map(|ev| ev.id);
        let matches = {
            let guard = self.shared.read_state();
            page.events
                .iter()
                .map(|ev| guard.chat.project_event(ev).0)
                .collect()
        };
        Ok(ChatSearchResult {
            matches,
            has_more: page.has_more,
            next_before_id,
        })
    }
}
