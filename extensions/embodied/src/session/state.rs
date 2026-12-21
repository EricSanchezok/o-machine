// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session state structures (`BodySession`, `ControlTickContext`, `ToolLeaseGuard`, and
//! persisted `SavedWorkRecord`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, RwLock};

use proto::BotId;
use proto::capability::InvocationChannel;
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::body::BodyConnectionHandle;
use crate::cerebellum::ResolvedCerebellum;
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{BodyHandshake, CerebellumTrajectoryRun, Directive, SessionState, Utterance};
use crate::host_port::EmbodiedHostPort;
use crate::session::activity::ActivityTracker;
use crate::session::control_loop::LatestPerceptionSlot;
use crate::session::escalation::EscalationGate;
use crate::session::hysteresis::{CommittedAxisValue, HysteresisPolicy};
use crate::session::recorder::SessionRecorder;
use crate::session::steady_state::SteadyStateTracker;

/// Snapshot passed to a single control-loop tick so zero locks are held across remote HTTP RTT.
pub(crate) struct ControlTickContext {
    pub(crate) directive: Directive,
    pub(crate) handshake: BodyHandshake,
    pub(crate) resolved: ResolvedCerebellum,
    pub(crate) handle: BodyConnectionHandle,
    pub(crate) hysteresis: HysteresisPolicy,
    pub(crate) runtime_cfg: EmbodiedRuntimeConfig,
    pub(crate) remote_session_id: String,
    pub(crate) step_cancel: CancelToken,
    pub(crate) rtc_frozen_prefix: Vec<Vec<f32>>,
    pub(crate) recent_steps: Vec<CerebellumTrajectoryRun>,
    pub(crate) axis_commits: BTreeMap<String, CommittedAxisValue>,
}

const MAX_RECENT_RELEVANT_UTTERANCES: usize = 16;
const PENDING_DIALOGUE_TTL_MS: i64 = 5_000;
/// Maximum safety ceiling for Turn-Scoped Brain Yield between consecutive mutating domain tools
/// inside a single active Brain turn before System-1 automatically resumes.
pub(super) const MAX_TURN_RESERVATION_MS: i64 = 25_000;

/// Pre-commit dialogue interruption snapshot returned when newer relevant speech or a pending
/// tail arrived after the Brain's current inference step began.
pub(super) struct DialogueInterrupt {
    pub(super) utterances: Vec<Utterance>,
    pub(super) pending: bool,
}

/// Per-Body monotonic dialogue watermark state synchronized causally with `bot_talk` (`last_accepted_by_inbox_seq`),
/// `BeforeInfer`, and concurrent Brain tool batches (`active_brain_calls`).
#[derive(Debug, Default)]
pub(super) struct DialogueWatermarkState {
    last_received_seq: Option<u64>,
    /// Only failed deliveries can be retried. Store sequence bounds, never message bodies.
    retry_batches: BTreeMap<String, (u64, u64)>,
    /// Under sustained overload, defer deduplication to the inbox's stable batch keys.
    retry_from_seq: Option<u64>,
    pub(super) latest_relevant_seq: u64,
    pub(super) last_accepted_by_inbox_seq: u64,
    pub(super) brain_seen_seq: u64,
    pub(super) deferred_seen_seq: u64,
    pub(super) active_brain_calls: usize,
    pub(super) pending: bool,
    pub(super) pending_since_ms: Option<i64>,
    pub(super) recent_relevant: VecDeque<Utterance>,
}

impl DialogueWatermarkState {
    /// Delivery can retry a batch after its tail. Only a new line can change pending state.
    pub(super) fn record_batch<'a>(
        &mut self,
        batch_id: &str,
        lines: &'a [Utterance],
        pending: bool,
        now_ms: i64,
    ) -> Option<&'a [Utterance]> {
        let offset = lines.partition_point(|line| Some(line.sequence) <= self.last_received_seq);
        let fresh = &lines[offset..];
        let max_seq = lines.last()?.sequence;
        if fresh.is_empty() {
            // A replay may follow a newer tail. It must not re-open pending,
            // advance the step gate, or expose a pre-lease prefix.
            let first = if let Some(&(first, last)) = self.retry_batches.get(batch_id) {
                if last != max_seq {
                    return None;
                }
                first
            } else {
                self.retry_from_seq?
            };
            let retry = &lines[lines.partition_point(|line| line.sequence < first)..];
            return (!retry.is_empty()).then_some(retry);
        }
        self.last_received_seq = Some(max_seq);
        for line in fresh {
            if line.relevant {
                self.latest_relevant_seq = self.latest_relevant_seq.max(line.sequence);
                if self.recent_relevant.len() >= MAX_RECENT_RELEVANT_UTTERANCES {
                    self.recent_relevant.pop_front();
                }
                self.recent_relevant.push_back(line.clone());
            }
        }
        self.pending = pending;
        self.pending_since_ms = pending.then_some(now_ms);
        Some(fresh)
    }

    pub(super) fn mark_delivery_failed(&mut self, batch_id: &str, first: u64, last: u64) {
        if self.retry_batches.len() < super::dialogue::DIALOGUE_QUEUE_CAPACITY {
            self.retry_batches
                .insert(batch_id.to_owned(), (first, last));
        } else {
            self.retry_from_seq = Some(self.retry_from_seq.map_or(first, |seq| seq.min(first)));
        }
    }

    pub(super) fn mark_accepted_by_inbox(&mut self, batch_id: &str, max_seq: u64) {
        self.retry_batches.remove(batch_id);
        self.last_accepted_by_inbox_seq = self.last_accepted_by_inbox_seq.max(max_seq);
    }

    pub(super) fn on_before_infer(&mut self) {
        if self.active_brain_calls == 0 {
            self.brain_seen_seq = self
                .brain_seen_seq
                .max(self.last_accepted_by_inbox_seq)
                .max(self.deferred_seen_seq);
        }
    }

    pub(super) fn begin_brain_call(&mut self) -> u64 {
        self.active_brain_calls = self.active_brain_calls.saturating_add(1);
        self.brain_seen_seq
    }

    pub(super) fn record_surfaced_watermark(&mut self, seq: u64) {
        self.deferred_seen_seq = self.deferred_seen_seq.max(seq);
    }

    pub(super) fn end_brain_call(&mut self) {
        self.active_brain_calls = self.active_brain_calls.saturating_sub(1);
        if self.active_brain_calls == 0 {
            self.brain_seen_seq = self.brain_seen_seq.max(self.deferred_seen_seq);
        }
    }

    pub(super) fn is_pending_active(&self, now_ms: i64) -> bool {
        self.pending
            && self
                .pending_since_ms
                .is_none_or(|since| now_ms.saturating_sub(since) < PENDING_DIALOGUE_TTL_MS)
    }

    pub(super) fn check_gate(
        &mut self,
        step_seen_seq: u64,
        now_ms: i64,
    ) -> Option<DialogueInterrupt> {
        let pending_active = self.is_pending_active(now_ms);
        let has_newer = self.latest_relevant_seq > step_seen_seq;
        if !pending_active && !has_newer {
            return None;
        }
        let utterances: Vec<Utterance> = self
            .recent_relevant
            .iter()
            .filter(|u| u.sequence > step_seen_seq)
            .cloned()
            .collect();
        if let Some(max_surfaced) = utterances.iter().map(|u| u.sequence).max() {
            self.deferred_seen_seq = self.deferred_seen_seq.max(max_surfaced);
        } else if has_newer {
            self.deferred_seen_seq = self.deferred_seen_seq.max(self.latest_relevant_seq);
        }
        Some(DialogueInterrupt {
            utterances,
            pending: pending_active,
        })
    }

    /// Synchronizes watermark baseline when a new Bot lease attaches to an already-connected Body
    /// without rolling backwards below the Body's live sequence.
    pub(super) fn reset_for_new_lease(&mut self) {
        let baseline = self.last_received_seq.unwrap_or_default();
        self.retry_batches.clear();
        self.retry_from_seq = None;
        self.latest_relevant_seq = baseline;
        self.last_accepted_by_inbox_seq = baseline;
        self.brain_seen_seq = baseline;
        self.deferred_seen_seq = baseline;
        self.active_brain_calls = 0;
        self.pending = false;
        self.pending_since_ms = None;
        self.recent_relevant.clear();
    }

    /// Full reset on Body transport disconnect / reconnect (1:1 lockstep with Body sequence reset).
    pub(super) fn reset_connection(&mut self) {
        *self = Self::default();
    }
}

pub(super) struct LastDispatchedChunk {
    pub(super) dispatched_at_ms: i64,
    pub(super) dt_ms: u32,
    pub(super) steps: Vec<Vec<f32>>,
    pub(super) last_latency_ms: u64,
}

#[derive(PartialEq, Eq)]
pub(super) enum ReservationRelease {
    Unchanged,
    IdleOrLocked,
    Resumed,
}

#[derive(Clone, Copy, Default)]
pub(super) struct ControlProgress {
    pub(super) acknowledged_revision: u64,
    pub(super) connection_generation: u64,
}

#[allow(clippy::struct_excessive_bools)]
pub(super) struct BodySession {
    pub(super) state: SessionState,
    pub(super) bound_bot_id: Option<BotId>,
    /// Monotonic lease epoch incremented on every attach/detach to invalidate queued deliveries.
    pub(super) lease_epoch: u64,
    /// Operator/host policy safety lock (never clearable by an untrusted Body event).
    pub(super) operator_safety_locked: bool,
    /// Local Body hardware/interlock safety lock reported via `SafetyLockChanged` / `ControlAck`.
    pub(super) body_safety_locked: bool,
    /// Operator emergency stop latch (never clearable by Body `HumanTakeover { active: false }`).
    pub(super) operator_emergency_stop: bool,
    pub(super) active_cerebellum_id: Option<String>,
    pub(super) remote_session_id: String,
    /// Serialize all access to the one work record across assignment, halt and reconnect.
    pub(super) work_io: Arc<tokio::sync::Mutex<()>>,
    pub(super) directive_revision: u64,
    pub(super) directive: Option<Directive>,
    /// `true` when `directive` was synthesized from `BodyHandshake.default_activity` rather than
    /// explicitly authored by a Brain `set_directive` call (default idle activity is never saved as
    /// interrupted work across reconnects).
    pub(super) is_default_activity: bool,
    pub(super) step_sequence: u64,
    pub(super) execute_sequence: u64,
    pub(super) control_revision: u64,
    /// Monotonic `(acked_directive_revision, connection_generation)` updated on every
    /// `body.control_ack` and bumped on connection reset so `send_stop_and_wait_for_ack` can await Body-side
    /// control application without racing subsequent domain tool invocations.
    pub(super) control_ack_tx: watch::Sender<ControlProgress>,
    pub(super) last_perception_sequence: u64,
    pub(super) last_perception_at_ms: Option<i64>,
    pub(super) last_perception_options_empty: bool,
    pub(super) last_summary_preview: Option<String>,
    pub(super) total_steps: u64,
    pub(super) steady_state_continued_ticks: u64,
    pub(super) stale_dropped_steps: u64,
    pub(super) total_escalations: u64,
    pub(super) hold_reason: Option<String>,
    /// Owning `om-ext-realtime` session ID when `PausedByHuman` was entered from a realtime
    /// Floor Control signal (`None` for hardware `BodyEvent::HumanTakeover` or operator e-stop).
    pub(super) human_takeover_realtime_session_id: Option<String>,
    /// Monotonic `floor.lease_epoch` of the active realtime floor takeover (guards against
    /// out-of-order release signals).
    pub(super) human_takeover_floor_epoch: Option<u64>,
    pub(super) active_step_cancel: CancelToken,
    pub(super) directive_timer_cancel: Option<CancelToken>,
    pub(super) next_tool_token_id: u64,
    pub(super) active_tool_cancels: BTreeMap<u64, CancelToken>,
    pub(super) active_physical_tools: BTreeSet<u64>,
    /// Start of the reservation between physical calls in the same Brain turn.
    /// Only a newer Body observation may request an early handoff.
    pub(super) turn_reservation_since_ms: Option<i64>,
    /// Tracks whether the bound specialist Bot is currently inside an active inference turn
    /// (`Some(true)` on `BotStatus::Running` / `BeforeInfer`, `Some(false)` on
    /// `BotStatus::Idle | Failed | Cancelled`, `None` before status signals are observed).
    pub(super) bot_turn_active: Option<bool>,
    pub(super) last_action_chunk: Option<LastDispatchedChunk>,
    pub(super) axis_commits: BTreeMap<String, CommittedAxisValue>,
    pub(super) steady_state: SteadyStateTracker,
    pub(super) activity: ActivityTracker,
    pub(super) escalation_gate: EscalationGate,
    pub(super) dialogue: DialogueWatermarkState,
    pub(super) recorder: SessionRecorder,
    pub(super) perception_slot: Arc<LatestPerceptionSlot>,
}

impl BodySession {
    pub(super) fn new(body_id: &str, trace_capacity: usize, now_ms: i64) -> Self {
        Self {
            remote_session_id: format!("sess_{body_id}_{now_ms}"),
            state: SessionState::Detached,
            bound_bot_id: None,
            lease_epoch: 0,
            operator_safety_locked: false,
            body_safety_locked: false,
            operator_emergency_stop: false,
            active_cerebellum_id: None,
            work_io: Arc::default(),
            directive_revision: 0,
            directive: None,
            is_default_activity: false,
            step_sequence: 0,
            execute_sequence: 0,
            control_revision: 0,
            control_ack_tx: watch::channel(ControlProgress::default()).0,
            last_perception_sequence: 0,
            last_perception_at_ms: None,
            last_perception_options_empty: false,
            last_summary_preview: None,
            total_steps: 0,
            steady_state_continued_ticks: 0,
            stale_dropped_steps: 0,
            total_escalations: 0,
            hold_reason: None,
            human_takeover_realtime_session_id: None,
            human_takeover_floor_epoch: None,
            active_step_cancel: CancelToken::new(),
            directive_timer_cancel: None,
            next_tool_token_id: 1,
            active_tool_cancels: BTreeMap::new(),
            active_physical_tools: BTreeSet::new(),
            turn_reservation_since_ms: None,
            bot_turn_active: None,
            last_action_chunk: None,
            axis_commits: BTreeMap::new(),
            steady_state: SteadyStateTracker::default(),
            activity: ActivityTracker::default(),
            escalation_gate: EscalationGate::default(),
            dialogue: DialogueWatermarkState::default(),
            recorder: SessionRecorder::new(trace_capacity),
            perception_slot: Arc::new(LatestPerceptionSlot::new()),
        }
    }

    /// Returns `true` when either the operator safety lock or Body local interlock is engaged.
    #[inline]
    pub(super) const fn is_safety_locked(&self) -> bool {
        self.operator_safety_locked || self.body_safety_locked
    }

    pub(super) fn cancel_in_flight_step(&mut self) {
        self.active_step_cancel.cancel();
        self.active_step_cancel = CancelToken::new();
        self.last_action_chunk = None;
    }

    pub(super) fn cancel_directive_timer(&mut self) {
        if let Some(cancel) = self.directive_timer_cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn compute_rtc_frozen_prefix(&self, now_ms: i64) -> Vec<Vec<f32>> {
        let Some(ref last) = self.last_action_chunk else {
            return Vec::new();
        };
        let step_ms = u64::from(last.dt_ms.max(1));
        let elapsed_ms = u64::try_from(now_ms.saturating_sub(last.dispatched_at_ms)).unwrap_or(0);
        let executed = usize::try_from(elapsed_ms / step_ms).unwrap_or(usize::MAX);
        if executed >= last.steps.len() {
            return Vec::new();
        }
        let freeze_len =
            usize::try_from(last.last_latency_ms.div_ceil(step_ms).max(1)).unwrap_or(1);
        let end = executed.saturating_add(freeze_len).min(last.steps.len());
        last.steps[executed..end].to_vec()
    }

    pub(super) fn cancel_all_tools(&mut self) {
        let cancels = std::mem::take(&mut self.active_tool_cancels);
        self.active_physical_tools.clear();
        self.turn_reservation_since_ms = None;
        for (_, tok) in cancels {
            tok.cancel();
        }
    }

    pub(super) fn start_default_activity(&mut self, intent: &str, now: i64) -> bool {
        if self.active_cerebellum_id.is_none()
            || self.is_safety_locked()
            || !(self.state == SessionState::ReadyIdle
                || (self.state == SessionState::BrainToolActive
                    && !self.active_physical_tools.is_empty()))
            || self.bound_bot_id.is_none()
        {
            return false;
        }
        self.directive = Some(Directive {
            directive_revision: self.directive_revision,
            intent: intent.to_owned(),
            rules: Vec::new(),
            params: serde_json::Map::new(),
            ttl_secs: None,
            created_at_ms: now,
            expires_at_ms: None,
        });
        self.is_default_activity = true;
        self.state = self.assigned_state();
        self.axis_commits.clear();
        self.steady_state.reset();
        self.escalation_gate.reset_for_new_directive();
        true
    }

    pub(super) const fn idle_or_locked_state(&self) -> SessionState {
        if self.is_safety_locked() {
            SessionState::SafetyLocked
        } else {
            SessionState::ReadyIdle
        }
    }

    /// Cancels in-flight actuation (and optionally domain tools + active directive), bumps
    /// `directive_revision`, transitions to `next_state`, and optionally records `hold_reason`.
    pub(super) fn halt_actuation(
        &mut self,
        next_state: SessionState,
        cancel_tools: bool,
        clear_directive: bool,
        hold_reason: Option<String>,
    ) -> u64 {
        self.cancel_in_flight_step();
        if cancel_tools {
            self.cancel_all_tools();
        }
        if clear_directive {
            self.cancel_directive_timer();
            self.directive = None;
            self.is_default_activity = false;
        }
        self.directive_revision = self.directive_revision.saturating_add(1);
        self.state =
            if next_state == SessionState::ReadyIdle && !self.active_physical_tools.is_empty() {
                SessionState::BrainToolActive
            } else {
                next_state
            };
        self.turn_reservation_since_ms = None;
        self.axis_commits.clear();
        self.steady_state.reset();
        self.human_takeover_realtime_session_id = None;
        self.human_takeover_floor_epoch = None;
        if hold_reason.is_some() {
            self.hold_reason = hold_reason;
        }
        self.directive_revision
    }

    /// Resets per-connection counters, cancels in-flight steps/tools, and clears the active
    /// directive on transport disconnect or superseding reconnect (preserving lease & holds).
    pub(super) fn reset_connection_state(
        &mut self,
    ) -> (Option<(String, String)>, Arc<LatestPerceptionSlot>) {
        self.control_revision = 0;
        self.control_ack_tx.send_modify(|progress| {
            progress.connection_generation = progress.connection_generation.saturating_add(1);
            progress.acknowledged_revision = 0;
        });
        self.last_perception_sequence = 0;
        self.last_perception_options_empty = false;
        self.dialogue.reset_connection();
        self.cancel_in_flight_step();
        self.cancel_directive_timer();
        self.cancel_all_tools();
        self.directive = None;
        self.is_default_activity = false;
        self.axis_commits.clear();
        self.steady_state.reset();
        self.activity.reset_silent();
        self.directive_revision = self.directive_revision.saturating_add(1);
        if matches!(
            self.state,
            SessionState::CerebellumActive | SessionState::BrainToolActive
        ) {
            self.state = self.idle_or_locked_state();
        }
        let reset = self
            .active_cerebellum_id
            .clone()
            .map(|cid| (cid, self.remote_session_id.clone()));
        (reset, Arc::clone(&self.perception_slot))
    }

    pub(super) fn turn_reservation_deadline_ms(&self) -> Option<i64> {
        self.turn_reservation_since_ms
            .map(|start| start.saturating_add(MAX_TURN_RESERVATION_MS))
    }

    fn has_bound_controller(&self) -> bool {
        self.bound_bot_id.is_some()
            && self
                .directive
                .as_ref()
                .is_some_and(|d| d.directive_revision == self.directive_revision)
            && !self.is_safety_locked()
            && !self.operator_emergency_stop
            && self.active_cerebellum_id.is_some()
    }

    /// Selecting an assignment never releases a physical call or a reserved turn.
    pub(super) fn assigned_state(&self) -> SessionState {
        if !self.active_physical_tools.is_empty() || self.turn_reservation_since_ms.is_some() {
            SessionState::BrainToolActive
        } else if self.has_bound_controller() {
            SessionState::CerebellumActive
        } else {
            self.idle_or_locked_state()
        }
    }

    pub(super) fn can_dispatch(&self) -> bool {
        self.state == SessionState::CerebellumActive
            && self.assigned_state() == SessionState::CerebellumActive
    }

    pub(super) fn release_turn_reservation(&mut self) -> ReservationRelease {
        if self.state != SessionState::BrainToolActive
            || !self.active_physical_tools.is_empty()
            || self.turn_reservation_since_ms.take().is_none()
        {
            return ReservationRelease::Unchanged;
        }
        self.state = self.assigned_state();
        if self.state == SessionState::CerebellumActive {
            ReservationRelease::Resumed
        } else {
            ReservationRelease::IdleOrLocked
        }
    }
}

pub(super) enum KnownLabel<'a> {
    Unknown,
    Observed(Option<&'a str>),
}

pub(super) fn bodies_bound_to_bot(
    sessions: &BTreeMap<String, BodySession>,
    bot_id: &BotId,
) -> Vec<String> {
    sessions
        .iter()
        .filter(|(_, s)| s.bound_bot_id.as_ref() == Some(bot_id))
        .map(|(id, _)| id.clone())
        .collect()
}

pub(super) struct LoopTaskHandle {
    pub(super) cancel: CancelToken,
    pub(super) join: JoinHandle<()>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SavedWorkRecord {
    pub(super) owner: BotId,
    pub(super) directive: Directive,
}

/// RAII guard keeping `DialogueWatermarkState::brain_seen_seq` frozen across all concurrent tool
/// calls in a Brain step and advancing it atomically once the batch completes.
pub(super) struct BrainCallGuard<'a> {
    pub(super) sessions: &'a RwLock<BTreeMap<String, BodySession>>,
    pub(super) body_id: String,
    pub(super) step_seen_seq: u64,
}

impl<'a> BrainCallGuard<'a> {
    pub(super) fn from_entered(
        sessions: &'a RwLock<BTreeMap<String, BodySession>>,
        body_id: &str,
        step_seen_seq: u64,
    ) -> Self {
        Self {
            sessions,
            body_id: body_id.to_owned(),
            step_seen_seq,
        }
    }

    pub(super) fn record_surfaced_watermark(&self, seq: u64) {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = guard.get_mut(&self.body_id) {
            session.dialogue.record_surfaced_watermark(seq);
        }
    }
}

impl Drop for BrainCallGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = guard.get_mut(&self.body_id) {
            session.dialogue.end_brain_call();
        }
    }
}

/// RAII guard guaranteeing `active_tool_cancels`, `active_physical_tools`, and
/// `SessionState::BrainToolActive` (with Turn-Scoped Yield when a Cerebellum directive is active)
/// are released on normal completion, error, or future drop.
pub(super) struct ToolLeaseGuard<'a> {
    pub(super) sessions: &'a RwLock<BTreeMap<String, BodySession>>,
    pub(super) host: &'a Arc<dyn EmbodiedHostPort>,
    pub(super) body_id: String,
    pub(super) tool_token_id: u64,
    pub(super) suspends_cerebellum: bool,
    pub(super) invocation_channel: InvocationChannel,
}

impl Drop for ToolLeaseGuard<'_> {
    fn drop(&mut self) {
        let now_ms = self.host.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = sessions.get_mut(&self.body_id) else {
            return;
        };
        session.active_tool_cancels.remove(&self.tool_token_id);
        // A cancellation request alone does not finish a sibling call. The
        // last physical guard owns the handoff, unless a stop retired it.
        if !self.suspends_cerebellum
            || !session.active_physical_tools.remove(&self.tool_token_id)
            || !session.active_physical_tools.is_empty()
            || session.state != SessionState::BrainToolActive
        {
            return;
        }
        let reserve = self.invocation_channel == InvocationChannel::DirectTool
            && session.bot_turn_active != Some(false)
            && session.has_bound_controller();
        session.turn_reservation_since_ms = reserve.then_some(now_ms);
        session.state = session.assigned_state();
        // Wake for immediate dispatch or to arm the reservation deadline.
        session.perception_slot.wake();
    }
}
