// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Channel timeline ledger (`Timeline::Channel(source_id)`), optimistic `idempotency_key` send
//! reconciliation, live `StreamFrame` projection, and short-lived `blob.presign` URL caching.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use proto::BlobId;
use proto::event::{Event, EventKind, Part, StreamFrame};
use rand::RngExt as _;

use crate::contract::{ChatMessage, ChatMessageRole, ChatPart, ChatSnapshot, StreamPreview};
use crate::runtime::reducer::ForegroundActivity;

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

/// Extracts a concise single-line preview snippet from an assistant [`Event`] for a `PetBubble`.
pub fn extract_bubble_preview(event: &Event) -> Option<String> {
    let EventKind::Assistant(turn) = &event.kind else {
        return None;
    };
    let text = turn
        .parts
        .iter()
        .find_map(Part::as_text)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let single_line = text.lines().next().unwrap_or(text).trim();
    if single_line.chars().count() <= 120 {
        Some(single_line.to_owned())
    } else {
        let truncated: String = single_line.chars().take(117).collect();
        Some(format!("{truncated}..."))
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
