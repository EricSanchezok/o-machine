// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-IM channel timeline ledger (`Timeline::Channel(source_id)`), optimistic `idempotency_key`
//! send reconciliation, ADR 0030 concurrent multi-trajectory tracking, Spec 0029 bidirectional
//! `reply_to`, and short-lived `blob.presign` URL caching.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use proto::control::EventSearchRequest;
use proto::event::{Event, EventKind, Part, Priority, Source, StreamFrame};
use proto::wire::DataClientFrame;
use proto::{BlobId, Map, Value};
use rand::RngExt as _;

use crate::contract::{
    AvatarCueKind, ChatActivity, ChatDeliveryState, ChatHistoryInput, ChatMessage, ChatMessageRole,
    ChatPart, ChatPresenceKind, ChatSearchInput, ChatSearchResult, ChatSnapshot, ConnectionState,
    HomieEvent, MessageOrigin, MessageOriginKind, SendMessageInput,
};
use crate::error::{HomieError, Result};
use crate::runtime::HomieRuntime;
use crate::runtime::reducer::ForegroundActivity;
use crate::runtime::session::spawn_blob_hydration;

const DEFAULT_HISTORY_LIMIT: usize = 50;
const DEFAULT_SEARCH_LIMIT: usize = 25;

/// Minimum remaining lifetime (`30s`) before a cached presigned blob ticket is refreshed.
const PRESIGN_REFRESH_MARGIN_MS: i64 = 30_000;

const MAX_BUBBLE_PREVIEW_CHARS: usize = 900;
const MAX_REPLY_PREVIEW_CHARS: usize = 64;
const MAX_TRACKED_STREAM_HISTORY: usize = 512;
const MAX_COALESCE_CHAIN_HOPS: usize = 32;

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

#[derive(Debug, Default, Clone)]
struct ActiveTurnState {
    activity: ForegroundActivity,
    active_capability: Option<String>,
    running_calls: HashMap<String, String>,
    trigger_event_ids: Vec<u64>,
    staged_send: bool,
    silent: bool,
    replied: bool,
    last_error: Option<String>,
}

impl ActiveTurnState {
    fn recompute_activity(&mut self) {
        if let Some((_, cap_name)) = self
            .running_calls
            .iter()
            .find(|(_, name)| name.as_str() == "send")
        {
            self.active_capability = Some(cap_name.clone());
            self.activity = ForegroundActivity::Speaking;
        } else if let Some((_, cap_name)) = self.running_calls.iter().next() {
            self.active_capability = Some(cap_name.clone());
            self.activity = ForegroundActivity::Inspecting;
        } else {
            self.active_capability = None;
            self.activity = if self.silent {
                ForegroundActivity::Idle
            } else if self.staged_send {
                ForegroundActivity::Speaking
            } else {
                ForegroundActivity::Reasoning
            };
        }
    }
}

/// Pure-IM in-memory projection of Homie's independent `Timeline::Channel(source_id)` ledger
/// supporting ADR 0030 concurrent multi-trajectory tracking and Spec 0029 `reply_to` quotes.
#[derive(Debug, Default)]
pub struct ChatState {
    self_source_id: Option<String>,
    committed: BTreeMap<u64, ChatMessage>,
    pending: Vec<PendingSend>,
    active_turns: BTreeMap<u64, ActiveTurnState>,
    event_to_turn: HashMap<u64, u64>,
    coalesced_into: HashMap<u64, u64>,
    ended_turns: HashSet<u64>,
    ended_turn_errors: HashMap<u64, String>,
    live_delivery: HashMap<u64, ChatDeliveryState>,
    unbound_error: Option<String>,
    has_more_history: bool,
    last_seen_event_id: u64,
    presign_cache: HashMap<String, CachedPresign>,
}

/// Only a page reaching the oldest loaded event can update backward pagination.
/// A tail refresh may have more pages even when the user has read to the start.
pub(super) fn page_reaches_oldest(events: &[Event], oldest_loaded: Option<u64>) -> bool {
    match (events.first(), oldest_loaded) {
        (Some(first), Some(oldest)) => first.id <= oldest,
        _ => true,
    }
}

impl ChatState {
    /// Records the authenticated Homie session's `SourceId` so messages from this client stay
    /// visually silent while external/scheduler/bot origins render feather-light attribution.
    pub fn set_self_source_id(&mut self, source_id: Option<String>) {
        self.self_source_id = source_id;
    }

    /// Clears all channel messages and concurrent trajectory state (e.g. when switching machines).
    pub fn reset(&mut self) {
        self.self_source_id = None;
        self.committed.clear();
        self.pending.clear();
        self.active_turns.clear();
        self.event_to_turn.clear();
        self.coalesced_into.clear();
        self.ended_turns.clear();
        self.ended_turn_errors.clear();
        self.live_delivery.clear();
        self.unbound_error = None;
        self.has_more_history = false;
        self.last_seen_event_id = 0;
        self.presign_cache.clear();
    }

    /// Returns the highest server-committed `Event::id` observed so far.
    #[inline]
    pub const fn last_seen_event_id(&self) -> u64 {
        self.last_seen_event_id
    }

    /// Returns the highest-priority Foreground activity across all active trajectories.
    pub fn activity(&self) -> ForegroundActivity {
        self.aggregate_activity().1
    }

    /// Returns the lightweight active Foreground presence snapshot without cloning messages.
    pub fn chat_activity(&self) -> ChatActivity {
        self.aggregate_activity().0
    }

    /// Name of the capability/tool currently executing across active trajectories, if any.
    pub fn active_capability(&self) -> Option<String> {
        self.aggregate_activity().2
    }

    /// Returns `true` when `turn_id` is not yet tracked among active or finished Foreground trajectories.
    pub fn is_new_turn(&self, turn_id: u64) -> bool {
        turn_id > 0
            && !self.active_turns.contains_key(&turn_id)
            && !self.ended_turns.contains(&turn_id)
    }

    /// Returns `true` when `turn_id` is an active, non-errored, non-coalesced Foreground
    /// trajectory eligible to emit a completion celebration cue on `StreamFrame::End`.
    pub(crate) fn is_clean_active_turn(&self, turn_id: u64) -> bool {
        turn_id > 0
            && !self.coalesced_into.contains_key(&turn_id)
            && self
                .active_turns
                .get(&turn_id)
                .is_some_and(|t| t.last_error.is_none())
    }

    /// Records a local optimistic user message prior to receiving `DataServerFrame::Ack`.
    pub fn record_pending(
        &mut self,
        idempotency_key: String,
        parts: Vec<ChatPart>,
        reply_to: Option<u64>,
    ) {
        self.unbound_error = None;
        let message = ChatMessage {
            id: idempotency_key.clone(),
            event_id: None,
            reply_to,
            role: ChatMessageRole::User,
            origin: None,
            parts,
            timestamp_ms: now_epoch_ms(),
            pending: true,
            interrupted: false,
            delivery: ChatDeliveryState::Sending,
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

    /// Reconciles `DataServerFrame::Ack { idempotency_key, event_id }`, preserving ordering even
    /// when `StreamFrame::TrajectoryBound` arrived ahead of `Ack`.
    pub fn apply_ack(&mut self, idempotency_key: &str, event_id: u64) {
        let initial_delivery = self.resolve_delivery_for_event(event_id);
        self.set_live_delivery(event_id, &initial_delivery);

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
            entry.message.delivery = initial_delivery;
        }
    }

    /// Applies a paginated `Sync` or `events_before` batch, returning any newly encountered blob
    /// IDs that need presigned download URLs.
    pub fn ingest_events(
        &mut self,
        events: &[Event],
        update_has_more: Option<bool>,
    ) -> Vec<BlobId> {
        if let Some(has_more) = update_has_more
            && page_reaches_oldest(events, self.committed.keys().next().copied())
        {
            self.has_more_history = has_more;
        }
        let mut uncached_blobs = Vec::new();
        for event in events {
            let needed = self.ingest_event(event);
            uncached_blobs.extend(needed);
        }
        dedup_blob_ids(uncached_blobs)
    }

    /// Applies a single persisted channel [`Event`] from historical `Sync` or pagination.
    pub fn ingest_event(&mut self, event: &Event) -> Vec<BlobId> {
        self.ingest_event_inner(event, false)
    }

    /// Applies a live `DataServerFrame::Event`: reconciles optimistic sends, settles answered
    /// user messages cleanly, and transitions replied trajectories into silent post-`send` wrap-up.
    pub fn ingest_live_event(&mut self, event: &Event) -> Vec<BlobId> {
        self.ingest_event_inner(event, true)
    }

    fn ingest_event_inner(&mut self, event: &Event, live: bool) -> Vec<BlobId> {
        if event.id > self.last_seen_event_id {
            self.last_seen_event_id = event.id;
        }

        let matched_pending = self.pending.iter().any(|p| {
            event
                .idempotency_key
                .as_deref()
                .is_some_and(|key| p.idempotency_key == key)
                || p.acked_event_id == Some(event.id)
        });
        if let Some(ref key) = event.idempotency_key {
            self.pending
                .retain(|p| p.idempotency_key != *key && p.acked_event_id != Some(event.id));
        } else {
            self.pending.retain(|p| p.acked_event_id != Some(event.id));
        }

        let (mut msg, uncached_blobs) = self.project_event(event);

        if matches!(event.kind, EventKind::User { .. }) {
            if let Some(delivery) = self.live_delivery.get(&event.id).cloned() {
                msg.delivery = delivery;
            } else if live && matched_pending {
                let resolved = self.resolve_delivery_for_event(event.id);
                self.set_live_delivery(event.id, &resolved);
                msg.delivery = resolved;
            }
        } else if live && matches!(event.kind, EventKind::Assistant(_)) {
            self.reconcile_live_assistant_reply(event.reply_to);
        }

        self.committed.insert(event.id, msg);
        uncached_blobs
    }

    fn reconcile_live_assistant_reply(&mut self, reply_to: Option<u64>) {
        self.unbound_error = None;

        if let Some(target_ev_id) = reply_to {
            self.live_delivery.remove(&target_ev_id);
            if let Some(target_msg) = self.committed.get_mut(&target_ev_id) {
                target_msg.delivery = ChatDeliveryState::Settled;
            }
            if let Some(&raw_turn) = self.event_to_turn.get(&target_ev_id) {
                let turn_id = self.resolve_chain(raw_turn);
                if let Some(turn) = self.active_turns.get_mut(&turn_id) {
                    turn.replied = true;
                    turn.staged_send = false;
                    let still_unanswered = turn
                        .trigger_event_ids
                        .iter()
                        .any(|ev_id| self.live_delivery.contains_key(ev_id));
                    if !still_unanswered {
                        turn.silent = true;
                        turn.recompute_activity();
                    }
                    return;
                }
            }
            // If `reply_to` quoted an older historical message whose trajectory already ended,
            // fall through so the active speaking/sole turn that produced this reply still
            // transitions cleanly to silent wrap-up and settles its own trigger events.
        }

        // Unquoted reply (or reply quoting a historical message): settle the speaking turn (or the
        // sole active non-silent turn) cleanly.
        let target_turn_id = self
            .active_turns
            .iter()
            .find(|(_, t)| t.activity == ForegroundActivity::Speaking && !t.silent)
            .map(|(id, _)| *id)
            .or_else(|| {
                let non_silent: Vec<u64> = self
                    .active_turns
                    .iter()
                    .filter(|(_, t)| !t.silent)
                    .map(|(id, _)| *id)
                    .collect();
                (non_silent.len() == 1).then(|| non_silent[0])
            });

        if let Some(turn_id) = target_turn_id {
            let triggers = if let Some(turn) = self.active_turns.get_mut(&turn_id) {
                turn.replied = true;
                turn.staged_send = false;
                turn.silent = true;
                turn.recompute_activity();
                turn.trigger_event_ids.clone()
            } else {
                Vec::new()
            };
            for ev_id in triggers {
                self.settle_event_delivery(ev_id);
            }
        } else if self.active_turns.is_empty() {
            // Legacy server without streaming frames: settle any waiting Delivered messages.
            let waiting: Vec<u64> = self
                .live_delivery
                .iter()
                .filter(|(_, d)| matches!(d, ChatDeliveryState::Delivered))
                .map(|(id, _)| *id)
                .collect();
            for ev_id in waiting {
                self.settle_event_delivery(ev_id);
            }
        }
    }

    /// Applies an ephemeral live `DataServerFrame::Stream` slice.
    ///
    /// Returns `true` when observable pure-IM state (`ChatActivity` or any message `delivery`)
    /// changed, allowing the session bridge to skip emitting redundant `ChatChanged` events on
    /// high-frequency token deltas.
    pub fn apply_stream_frame(&mut self, turn_id: u64, frame: &StreamFrame) -> bool {
        if turn_id > 0 && self.ended_turns.contains(&turn_id) {
            return false;
        }
        let before_activity = self.aggregate_activity().0;
        let mut delivery_changed = false;

        match frame {
            StreamFrame::TrajectoryBound { triggers, .. } if turn_id > 0 => {
                delivery_changed = self.apply_trajectory_bound(turn_id, triggers);
            }
            StreamFrame::TrajectoryCoalesced { into_turn_id }
                if turn_id > 0 && *into_turn_id > 0 =>
            {
                delivery_changed = self.apply_trajectory_coalesced(turn_id, *into_turn_id);
            }
            StreamFrame::TrajectoryRebased { .. } if turn_id > 0 => {
                if let Some(turn) = self.active_turns.get_mut(&turn_id) {
                    turn.running_calls.clear();
                    turn.active_capability = None;
                    turn.staged_send = false;
                    turn.silent = false;
                    turn.last_error = None;
                    turn.activity = ForegroundActivity::Reasoning;
                }
            }
            StreamFrame::Reasoning { .. } | StreamFrame::Text { .. } if turn_id > 0 => {
                let turn = self.active_turns.entry(turn_id).or_default();
                if !turn.silent && !turn.staged_send && turn.running_calls.is_empty() {
                    turn.activity = ForegroundActivity::Reasoning;
                }
            }
            StreamFrame::CapabilityCall { call_id, name, .. } if turn_id > 0 => {
                let turn = self.active_turns.entry(turn_id).or_default();
                if name != "send" {
                    turn.silent = false;
                    turn.staged_send = false;
                }
                turn.running_calls.insert(call_id.clone(), name.clone());
                turn.recompute_activity();
            }
            StreamFrame::CapabilityResult {
                call_id,
                name,
                is_error,
                staged,
                ..
            } if turn_id > 0 => {
                let turn = self.active_turns.entry(turn_id).or_default();
                turn.running_calls.remove(call_id);
                if name == "send" && !is_error && *staged {
                    turn.staged_send = true;
                }
                turn.recompute_activity();
            }
            StreamFrame::Error { message, .. } => {
                delivery_changed = self.apply_stream_error(turn_id, message);
            }
            StreamFrame::End { .. } if turn_id > 0 => {
                delivery_changed = self.apply_stream_end(turn_id);
            }
            _ => {}
        }

        delivery_changed || self.aggregate_activity().0 != before_activity
    }

    fn apply_trajectory_bound(
        &mut self,
        turn_id: u64,
        triggers: &[proto::TrajectoryTrigger],
    ) -> bool {
        self.trim_history_if_needed();
        self.unbound_error = None;
        let mut bound_ids = Vec::with_capacity(triggers.len());
        {
            let turn = self
                .active_turns
                .entry(turn_id)
                .or_insert_with(|| ActiveTurnState {
                    activity: ForegroundActivity::Reasoning,
                    ..ActiveTurnState::default()
                });
            for trigger in triggers {
                if let Some(ev_id) = trigger.channel_event_id {
                    if !turn.trigger_event_ids.contains(&ev_id) {
                        turn.trigger_event_ids.push(ev_id);
                    }
                    bound_ids.push(ev_id);
                }
            }
        }
        let mut delivery_changed = false;
        let state = ChatDeliveryState::Processing { turn_id };
        for ev_id in bound_ids {
            self.event_to_turn.insert(ev_id, turn_id);
            if self.is_live_user_event(ev_id) && self.set_live_delivery(ev_id, &state) {
                delivery_changed = true;
            }
        }
        delivery_changed
    }

    fn apply_trajectory_coalesced(&mut self, turn_id: u64, into_turn_id: u64) -> bool {
        self.trim_history_if_needed();
        self.coalesced_into.insert(turn_id, into_turn_id);
        let resolved_target = self.resolve_chain(into_turn_id);
        let moved_triggers = self
            .active_turns
            .remove(&turn_id)
            .map(|t| t.trigger_event_ids)
            .unwrap_or_default();
        {
            let target_turn =
                self.active_turns
                    .entry(resolved_target)
                    .or_insert_with(|| ActiveTurnState {
                        activity: ForegroundActivity::Reasoning,
                        ..ActiveTurnState::default()
                    });
            for &ev_id in &moved_triggers {
                if !target_turn.trigger_event_ids.contains(&ev_id) {
                    target_turn.trigger_event_ids.push(ev_id);
                }
            }
        }
        let mut delivery_changed = false;
        let state = ChatDeliveryState::Processing {
            turn_id: resolved_target,
        };
        for ev_id in moved_triggers {
            self.event_to_turn.insert(ev_id, resolved_target);
            if self.is_live_user_event(ev_id) && self.set_live_delivery(ev_id, &state) {
                delivery_changed = true;
            }
        }
        delivery_changed
    }

    fn apply_stream_error(&mut self, turn_id: u64, message: &str) -> bool {
        if turn_id == 0 {
            if let Some(entry) = self.pending.iter_mut().find(|p| p.acked_event_id.is_none()) {
                entry.message.pending = false;
                entry.message.delivery = ChatDeliveryState::Failed {
                    message: message.to_owned(),
                };
                return true;
            }
            self.unbound_error = Some(message.to_owned());
            return false;
        }
        let turn = self.active_turns.entry(turn_id).or_default();
        turn.silent = false;
        turn.last_error = Some(message.to_owned());
        if turn.trigger_event_ids.is_empty() {
            self.unbound_error = Some(message.to_owned());
        }
        false
    }

    fn apply_stream_end(&mut self, turn_id: u64) -> bool {
        self.trim_history_if_needed();
        self.ended_turns.insert(turn_id);
        let finished = self.active_turns.remove(&turn_id);
        if self.coalesced_into.contains_key(&turn_id) {
            return false;
        }
        let mut delivery_changed = false;
        if let Some(turn) = finished {
            if let Some(err_msg) = turn.last_error
                && !turn.replied
            {
                self.ended_turn_errors.insert(turn_id, err_msg.clone());
                if turn.trigger_event_ids.is_empty() {
                    self.unbound_error = Some(err_msg);
                } else {
                    let failed = ChatDeliveryState::Failed { message: err_msg };
                    for ev_id in turn.trigger_event_ids {
                        if self.set_live_delivery(ev_id, &failed) {
                            delivery_changed = true;
                        }
                    }
                }
            } else {
                for ev_id in turn.trigger_event_ids {
                    if self.settle_event_delivery(ev_id) {
                        delivery_changed = true;
                    }
                }
            }
        }
        if self.active_turns.is_empty() {
            let waiting: Vec<u64> = self
                .live_delivery
                .iter()
                .filter(|(_, d)| matches!(d, ChatDeliveryState::Delivered))
                .map(|(id, _)| *id)
                .collect();
            for ev_id in waiting {
                if self.settle_event_delivery(ev_id) {
                    delivery_changed = true;
                }
            }
        }
        delivery_changed
    }

    /// Cancels one specific tracked trajectory (`Some(turn_id)`) or clears all active trajectories
    /// (`None`) locally after invoking `timeline.cancel` or on disconnect.
    pub fn cancel_local_turn(&mut self, turn_id: Option<u64>) {
        self.trim_history_if_needed();
        if let Some(tid) = turn_id {
            if tid > 0 {
                self.ended_turns.insert(tid);
            }
            let triggers = self
                .active_turns
                .remove(&tid)
                .map(|t| t.trigger_event_ids)
                .unwrap_or_default();
            for ev_id in triggers {
                self.settle_event_delivery(ev_id);
            }
            let matching_live: Vec<u64> = self
                .live_delivery
                .iter()
                .filter(|(_, d)| matches!(d, ChatDeliveryState::Processing { turn_id } if *turn_id == tid))
                .map(|(id, _)| *id)
                .collect();
            for ev_id in matching_live {
                self.settle_event_delivery(ev_id);
            }
            if self.active_turns.is_empty() {
                self.unbound_error = None;
            }
        } else {
            self.ended_turns.extend(self.active_turns.keys().copied());
            self.clear_stream();
        }
    }

    /// Clears all active streaming trajectories when cancelling all turns or disconnecting, and
    /// transitions unacknowledged optimistic sends out of `Sending` so disconnects never leave
    /// stuck spinners.
    pub fn clear_stream(&mut self) {
        self.active_turns.clear();
        self.unbound_error = None;
        for pending in &mut self.pending {
            if pending.acked_event_id.is_none()
                && matches!(pending.message.delivery, ChatDeliveryState::Sending)
            {
                pending.message.pending = false;
                pending.message.delivery = ChatDeliveryState::Failed {
                    message: "连接已断开，请确认发送状态或重试".to_owned(),
                };
            }
        }
        let to_settle: Vec<u64> = self
            .live_delivery
            .iter()
            .filter(|(_, d)| {
                matches!(
                    d,
                    ChatDeliveryState::Delivered | ChatDeliveryState::Processing { .. }
                )
            })
            .map(|(id, _)| *id)
            .collect();
        for ev_id in to_settle {
            self.settle_event_delivery(ev_id);
        }
    }

    /// Extracts a compact single-line preview of the target message referenced by `event.reply_to`
    /// ONLY when `reply_to` skips across another message (out-of-order concurrent reply or explicit
    /// historical quote); returns `None` for ordinary sequential adjacent turns.
    pub fn non_adjacent_reply_preview(&self, event: &Event) -> Option<String> {
        let target_id = event.reply_to?;
        if let Some((&prev_id, _)) = self.committed.range(..event.id).next_back()
            && prev_id == target_id
        {
            return None;
        }
        let target_msg = self.committed.get(&target_id)?;
        let raw = target_msg.parts.iter().find_map(|part| match part {
            ChatPart::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            ChatPart::Attachment { name, .. } => name.as_deref().or(Some("[附件]")),
            ChatPart::Text { .. } | ChatPart::Presentation { .. } => None,
        })?;
        let compact = single_line_preview(raw, MAX_REPLY_PREVIEW_CHARS);
        (!compact.is_empty()).then_some(compact)
    }

    pub(super) fn clear_attachment_urls(&mut self) {
        self.presign_cache.clear();
        for message in self
            .committed
            .values_mut()
            .chain(self.pending.iter_mut().map(|p| &mut p.message))
        {
            super::blob::clear_attachment_urls(&mut message.parts);
        }
    }

    /// Returns a fresh cached presigned URL `(url, expires_at_ms)` if still safely before expiry.
    pub fn cached_presigned_url(&self, blob_id: &str) -> Option<(String, i64)> {
        let now_ms = now_epoch_ms();
        self.presign_cache
            .get(blob_id)
            .filter(|entry| entry.expires_at_ms.saturating_sub(now_ms) > PRESIGN_REFRESH_MARGIN_MS)
            .map(|entry| (entry.url.clone(), entry.expires_at_ms))
    }

    /// Records a newly minted presigned URL, prunes expired tickets, and patches any referencing
    /// messages in place.
    pub fn record_presigned_url(&mut self, blob_id: &str, url: &str, expires_at_ms: i64) {
        let now_ms = now_epoch_ms();
        self.presign_cache
            .retain(|_, entry| entry.expires_at_ms > now_ms);
        if self.presign_cache.len() >= MAX_TRACKED_STREAM_HISTORY
            && !self.presign_cache.contains_key(blob_id)
            && let Some(oldest_key) = self
                .presign_cache
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at_ms)
                .map(|(key, _)| key.clone())
        {
            self.presign_cache.remove(&oldest_key);
        }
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
                Part::Data { kind, .. } if kind == proto::presentation::PRESENTATION_KIND => {
                    if let Some(document_id) = om_ext_ui::contract::document_id(part) {
                        parts.push(ChatPart::Presentation {
                            document_id: document_id.to_string(),
                        });
                    }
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

        let origin = matches!(role, ChatMessageRole::User)
            .then(|| {
                classify_message_origin(
                    self.self_source_id.as_deref(),
                    event.source.as_ref(),
                    raw_parts,
                )
            })
            .flatten();

        let msg = ChatMessage {
            id: format!("ev_{}", event.id),
            event_id: Some(event.id),
            reply_to: event.reply_to,
            role,
            origin,
            parts,
            timestamp_ms: event.created_at,
            pending: false,
            interrupted: event.interrupted,
            delivery: ChatDeliveryState::Settled,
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
        let (activity, _, _) = self.aggregate_activity();
        ChatSnapshot {
            messages,
            activity,
            has_more_history: self.has_more_history,
            oldest_event_id,
        }
    }

    fn aggregate_activity(&self) -> (ChatActivity, ForegroundActivity, Option<String>) {
        let mut active_turn_count: usize = 0;
        let mut unseen_bound_turns: usize = 0;
        let mut best_fg = ForegroundActivity::Idle;
        let mut best_cap: Option<String> = None;

        for turn in self.active_turns.values() {
            if turn.silent {
                continue;
            }
            active_turn_count += 1;
            if !turn.trigger_event_ids.is_empty()
                && turn.trigger_event_ids.iter().all(|ev_id| {
                    !self.committed.contains_key(ev_id) && !self.live_delivery.contains_key(ev_id)
                })
            {
                unseen_bound_turns += 1;
            }
            if activity_rank(turn.activity) > activity_rank(best_fg) {
                best_fg = turn.activity;
                best_cap.clone_from(&turn.active_capability);
            }
        }

        let sending_count = self
            .pending
            .iter()
            .filter(|p| {
                p.acked_event_id.is_none()
                    && matches!(p.message.delivery, ChatDeliveryState::Sending)
            })
            .count()
            .saturating_sub(unseen_bound_turns);
        let delivered_waiting_count = self
            .live_delivery
            .values()
            .filter(|d| matches!(d, ChatDeliveryState::Delivered))
            .count();
        let unbound_waiting = sending_count + delivered_waiting_count;

        let total_active = if active_turn_count > 0
            && self
                .active_turns
                .values()
                .all(|t| t.trigger_event_ids.is_empty())
        {
            // Legacy server without `TrajectoryBound`: avoid double-counting waiting messages.
            active_turn_count.max(unbound_waiting)
        } else {
            active_turn_count + unbound_waiting
        };

        if total_active > 0 && best_fg == ForegroundActivity::Idle {
            best_fg = ForegroundActivity::Reasoning;
        }

        let kind = match best_fg {
            ForegroundActivity::Idle => ChatPresenceKind::Idle,
            ForegroundActivity::Listening | ForegroundActivity::Reasoning => {
                ChatPresenceKind::Thinking
            }
            ForegroundActivity::Inspecting => ChatPresenceKind::Working,
            ForegroundActivity::Speaking => ChatPresenceKind::Replying,
        };

        let activity = ChatActivity {
            active_count: u32::try_from(total_active).unwrap_or(u32::MAX),
            kind,
            last_error: self.unbound_error.clone(),
        };
        (activity, best_fg, best_cap)
    }

    fn resolve_chain(&self, start_turn_id: u64) -> u64 {
        let mut cur = start_turn_id;
        for _ in 0..MAX_COALESCE_CHAIN_HOPS {
            match self.coalesced_into.get(&cur) {
                Some(&next) if next != cur => cur = next,
                _ => break,
            }
        }
        cur
    }

    fn resolve_delivery_for_event(&self, event_id: u64) -> ChatDeliveryState {
        if let Some(&raw_turn) = self.event_to_turn.get(&event_id) {
            let resolved = self.resolve_chain(raw_turn);
            if let Some(turn) = self.active_turns.get(&resolved) {
                if turn.silent {
                    return ChatDeliveryState::Settled;
                }
                return ChatDeliveryState::Processing { turn_id: resolved };
            }
            if let Some(err) = self.ended_turn_errors.get(&resolved) {
                return ChatDeliveryState::Failed {
                    message: err.clone(),
                };
            }
            if self.ended_turns.contains(&resolved) {
                return ChatDeliveryState::Settled;
            }
        }
        ChatDeliveryState::Delivered
    }

    fn is_live_user_event(&self, event_id: u64) -> bool {
        self.live_delivery.contains_key(&event_id)
            || self
                .pending
                .iter()
                .any(|p| p.acked_event_id == Some(event_id))
    }

    fn set_live_delivery(&mut self, event_id: u64, next: &ChatDeliveryState) -> bool {
        let prev = self.live_delivery.get(&event_id);
        let changed = prev != Some(next);
        if *next == ChatDeliveryState::Settled {
            self.live_delivery.remove(&event_id);
        } else {
            self.live_delivery.insert(event_id, next.clone());
        }
        if let Some(msg) = self.committed.get_mut(&event_id) {
            msg.delivery = next.clone();
        }
        for pending in &mut self.pending {
            if pending.acked_event_id == Some(event_id) {
                pending.message.delivery = next.clone();
            }
        }
        changed
    }

    fn settle_event_delivery(&mut self, event_id: u64) -> bool {
        let had = self.live_delivery.remove(&event_id).is_some();
        if let Some(msg) = self.committed.get_mut(&event_id)
            && msg.delivery != ChatDeliveryState::Settled
        {
            msg.delivery = ChatDeliveryState::Settled;
            return true;
        }
        for pending in &mut self.pending {
            if pending.acked_event_id == Some(event_id)
                && pending.message.delivery != ChatDeliveryState::Settled
            {
                pending.message.delivery = ChatDeliveryState::Settled;
                return true;
            }
        }
        had
    }

    fn trim_history_if_needed(&mut self) {
        if self.event_to_turn.len() > MAX_TRACKED_STREAM_HISTORY {
            let keep_recent = MAX_TRACKED_STREAM_HISTORY / 2;
            let mut sorted_ids: Vec<u64> = self.event_to_turn.keys().copied().collect();
            sorted_ids.sort_unstable();
            let cutoff_id = sorted_ids
                .len()
                .checked_sub(keep_recent)
                .and_then(|idx| sorted_ids.get(idx).copied())
                .unwrap_or(0);
            let active_turns = &self.active_turns;
            let live_delivery = &self.live_delivery;
            self.event_to_turn.retain(|ev_id, turn_id| {
                *ev_id >= cutoff_id
                    || live_delivery.contains_key(ev_id)
                    || active_turns.contains_key(turn_id)
            });
        }

        let needs_turn_prune = self.coalesced_into.len() > MAX_TRACKED_STREAM_HISTORY
            || self.ended_turns.len() > MAX_TRACKED_STREAM_HISTORY
            || self.ended_turn_errors.len() > MAX_TRACKED_STREAM_HISTORY;
        if !needs_turn_prune {
            return;
        }

        // Compute the full transitive closure of turns reachable from retained `event_to_turn`
        // mappings and `active_turns` through `coalesced_into` so multi-hop chains (`T1 -> T2 -> T3`)
        // never lose intermediate hops or terminal `ended_turns`/`ended_turn_errors` outcomes.
        let mut reachable: HashSet<u64> = self.event_to_turn.values().copied().collect();
        reachable.extend(self.active_turns.keys().copied());
        let mut frontier: Vec<u64> = reachable.iter().copied().collect();
        while let Some(tid) = frontier.pop() {
            if let Some(&next) = self.coalesced_into.get(&tid)
                && reachable.insert(next)
            {
                frontier.push(next);
            }
        }

        if self.coalesced_into.len() > MAX_TRACKED_STREAM_HISTORY {
            self.coalesced_into
                .retain(|from_id, to_id| reachable.contains(from_id) || reachable.contains(to_id));
        }
        if self.ended_turns.len() > MAX_TRACKED_STREAM_HISTORY {
            self.ended_turns.retain(|tid| reachable.contains(tid));
        }
        if self.ended_turn_errors.len() > MAX_TRACKED_STREAM_HISTORY {
            self.ended_turn_errors
                .retain(|tid, _| reachable.contains(tid));
        }
    }
}

const fn activity_rank(activity: ForegroundActivity) -> u8 {
    match activity {
        ForegroundActivity::Idle => 0,
        ForegroundActivity::Listening => 1,
        ForegroundActivity::Reasoning => 2,
        ForegroundActivity::Inspecting => 3,
        ForegroundActivity::Speaking => 4,
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn single_line_preview(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&compact, max_chars)
}

/// Classifies the origin of an incoming `EventKind::User` message across both Channel and Bot
/// timelines, returning `None` when the message came from the current Homie session itself.
pub fn classify_message_origin(
    self_source_id: Option<&str>,
    source: Option<&Source>,
    parts: &[Part],
) -> Option<MessageOrigin> {
    if let Some(src) = source {
        let src_id = src.id.as_str();
        if self_source_id.is_some_and(|me| me == src_id) {
            return None;
        }
        return match src.kind.as_str() {
            "foreground" => Some(MessageOrigin {
                kind: MessageOriginKind::Foreground,
                label: None,
            }),
            "bot" => {
                let label = extract_meta_str(&src.meta, &["bot_name", "name", "label"])
                    .or_else(|| parse_bot_name_from_header(parts))
                    .or_else(|| strip_prefix_non_empty(src_id, "bot:"));
                Some(MessageOrigin {
                    kind: MessageOriginKind::Bot,
                    label,
                })
            }
            "cron" => Some(MessageOrigin {
                kind: MessageOriginKind::Scheduler,
                label: extract_meta_str(&src.meta, &["job_name", "title", "label"]),
            }),
            "extension" => {
                if is_scheduler_source_id(src_id) {
                    Some(MessageOrigin {
                        kind: MessageOriginKind::Scheduler,
                        label: extract_meta_str(&src.meta, &["job_name", "title", "label"]),
                    })
                } else {
                    Some(MessageOrigin {
                        kind: MessageOriginKind::Extension,
                        label: extract_meta_str(&src.meta, &["label", "name"])
                            .or_else(|| strip_prefix_non_empty(src_id, "ext:")),
                    })
                }
            }
            "kernel" | "system" => Some(MessageOrigin {
                kind: MessageOriginKind::System,
                label: extract_meta_str(&src.meta, &["label", "name"]),
            }),
            "cli" => Some(MessageOrigin {
                kind: MessageOriginKind::Cli,
                label: extract_meta_str(&src.meta, &["label", "device_label", "name"])
                    .or_else(|| strip_prefix_non_empty(src_id, "cli:")),
            }),
            _ => {
                if src_id.starts_with("cli:") {
                    return Some(MessageOrigin {
                        kind: MessageOriginKind::Cli,
                        label: extract_meta_str(&src.meta, &["label", "device_label", "name"])
                            .or_else(|| strip_prefix_non_empty(src_id, "cli:")),
                    });
                }
                if self_source_id.is_some() {
                    let label = extract_meta_str(&src.meta, &["label", "device_label", "name"])
                        .or_else(|| {
                            src_id
                                .strip_prefix("control:")
                                .or_else(|| src_id.strip_prefix("channel:"))
                                .or(Some(src_id))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                        });
                    return Some(MessageOrigin {
                        kind: MessageOriginKind::ExternalClient,
                        label,
                    });
                }
                None
            }
        };
    }

    if let Some(Part::Text { text }) = parts.first() {
        let trimmed = text.trim_start();
        if trimmed.starts_with("[from: foreground]") {
            return Some(MessageOrigin {
                kind: MessageOriginKind::Foreground,
                label: None,
            });
        }
        if let Some(label) = parse_bot_name_from_header(parts) {
            return Some(MessageOrigin {
                kind: MessageOriginKind::Bot,
                label: Some(label),
            });
        }
        if trimmed.starts_with("[from: bot:") {
            return Some(MessageOrigin {
                kind: MessageOriginKind::Bot,
                label: None,
            });
        }
    }
    None
}

fn extract_meta_str(meta: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        meta.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn strip_prefix_non_empty(raw: &str, prefix: &str) -> Option<String> {
    let stripped = raw.strip_prefix(prefix).unwrap_or(raw).trim();
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

fn is_scheduler_source_id(src_id: &str) -> bool {
    src_id == "ext:scheduler" || src_id == "scheduler" || src_id.ends_with(":scheduler")
}

fn parse_bot_name_from_header(parts: &[Part]) -> Option<String> {
    let Part::Text { text } = parts.first()? else {
        return None;
    };
    let rest = text.trim_start().strip_prefix("[from: bot:")?;
    let inside = rest.split(']').next()?;
    inside
        .split_once('(')
        .map(|(_, right)| right.trim_end_matches(')').trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = inside.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .map(ToOwned::to_owned)
}

/// Extracts a clean multi-paragraph Markdown preview snippet and truncation flag from an assistant
/// [`Event`] for a `PetBubble`.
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

/// Prefer raster signatures, then general content detection with ZIP/XML
/// refinement. A suffix is a hint when the bytes do not identify a format.
pub fn detect_attachment_mime(path: &Path, bytes: &[u8]) -> String {
    if let Some(format) = raster::RasterFormat::detect(bytes) {
        return format.mime().to_owned();
    }
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);

    // A second, weaker signature detector must not override a rejected
    // bitmap header or mistake an image sequence for a still.
    if let Some(kind) =
        infer::get(bytes).filter(|kind| raster::RasterFormat::from_mime(kind.mime_type()).is_none())
    {
        let detected = kind.mime_type();
        if detected == "application/zip"
            && let Some(refined) = refine_zip_container_mime(ext.as_deref())
        {
            return refined.to_owned();
        }
        if detected == "text/xml" && ext.as_deref() == Some("svg") {
            return "image/svg+xml".to_owned();
        }
        return detected.to_owned();
    }

    let hint = infer_extension_mime(ext.as_deref());
    if !bytes.is_empty() && raster::RasterFormat::from_mime(hint).is_some() {
        return "application/octet-stream".to_owned();
    }
    hint.to_owned()
}

fn refine_zip_container_mime(ext: Option<&str>) -> Option<&'static str> {
    match ext {
        Some("docx") => {
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        }
        Some("xlsx") => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        Some("pptx") => {
            Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
        }
        Some("odt") => Some("application/vnd.oasis.opendocument.text"),
        Some("ods") => Some("application/vnd.oasis.opendocument.spreadsheet"),
        Some("odp") => Some("application/vnd.oasis.opendocument.presentation"),
        Some("epub") => Some("application/epub+zip"),
        _ => None,
    }
}

fn infer_extension_mime(ext: Option<&str>) -> &'static str {
    if let Some(ooxml) = refine_zip_container_mime(ext) {
        return ooxml;
    }
    if let Some(format) = ext.and_then(raster::RasterFormat::from_extension) {
        return format.mime();
    }
    match ext {
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("doc") => "application/msword",
        Some("xls") => "application/vnd.ms-excel",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("json") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "application/yaml",
        Some("csv") => "text/csv",
        Some("md" | "markdown") => "text/markdown",
        Some(
            "txt" | "log" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cpp"
            | "sh",
        ) => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("xml") => "application/xml",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        _ => "application/octet-stream",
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

    /// Verifies all staged `upload_ids` are ready in the active session, records an optimistic
    /// message with pre-warmed presigned URLs, transmits an idempotent `DataClientFrame::Send`
    /// frame immediately over the Data Plane, and consumes the dispatched staged uploads.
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
        if trimmed_text.is_empty() && input.upload_ids.is_empty() {
            return Err(HomieError::InvalidArgument(
                "message must contain text or at least one attachment".to_owned(),
            ));
        }
        if matches!(input.reply_to, Some(0)) {
            return Err(HomieError::InvalidArgument(
                "reply_to must be a positive event ID (>= 1)".to_owned(),
            ));
        }
        tracing::info!(
            text_len = trimmed_text.len(),
            attachments = input.upload_ids.len(),
            urgent = input.urgent,
            reply_to = ?input.reply_to,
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

        let uploaded = self.resolve_ready_uploads(session.generation, &input.upload_ids)?;
        proto_parts.extend(uploaded.proto_parts);
        ui_parts.extend(uploaded.ui_parts);

        let idempotency_key = generate_idempotency_key();
        let (optimistic_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            if !self.shared.is_current_session(session.generation)
                || guard.connection != ConnectionState::Connected
            {
                return Err(HomieError::NotConnected);
            }
            for (blob_id, url, expires_at_ms) in &uploaded.presigned {
                guard
                    .chat
                    .record_presigned_url(blob_id, url, *expires_at_ms);
            }
            guard
                .chat
                .record_pending(idempotency_key.clone(), ui_parts, input.reply_to);
            guard.clear_bubbles();
            (guard.chat.snapshot(), guard.avatar_intent())
        };
        self.shared
            .emit(HomieEvent::ChatChanged(optimistic_snap.clone()));
        self.shared.emit(HomieEvent::AvatarChanged(avatar_snap));

        let priority = if input.urgent {
            Priority::Urgent
        } else {
            Priority::High
        };
        let frame = DataClientFrame::Send {
            idempotency_key: idempotency_key.clone(),
            parts: proto_parts,
            priority,
            reply_to: input.reply_to,
            meta: Map::new(),
        };
        if session.data_tx.send(frame).await.is_err() {
            let maybe_rolled_back = {
                let mut guard = self.shared.write_state();
                if self.shared.is_current_session(session.generation) {
                    guard.chat.rollback_pending(&idempotency_key);
                    Some((guard.chat.snapshot(), guard.avatar_intent()))
                } else {
                    None
                }
            };
            if let Some((rolled_back, rolled_avatar)) = maybe_rolled_back {
                self.shared.emit(HomieEvent::ChatChanged(rolled_back));
                self.shared.emit(HomieEvent::AvatarChanged(rolled_avatar));
            }
            return Err(HomieError::NotConnected);
        }

        self.consume_ready_uploads(&input.upload_ids);
        Ok(optimistic_snap)
    }

    /// Cancels one specific active Foreground trajectory (`Some(turn_id)`) or cancels all active
    /// trajectories & purges queued inputs (`None`) for Homie's channel.
    pub async fn cancel_turn(&self, turn_id: Option<u64>) -> Result<()> {
        let session = self.active_session()?;
        if turn_id.is_none() {
            let _ = session.data_tx.send(DataClientFrame::Cancel).await;
        }
        let _ = session.client.timeline().cancel(None, turn_id).await?;
        let (chat_snap, avatar_snap) = {
            let mut guard = self.shared.write_state();
            if !self.shared.is_current_session(session.generation) {
                return Err(HomieError::NotConnected);
            }
            guard.chat.cancel_local_turn(turn_id);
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
            if !self.shared.is_current_session(session.generation) {
                return Err(HomieError::NotConnected);
            }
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
