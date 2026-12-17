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
pub(super) const BRAIN_TURN_YIELD_CAP_MS: i64 = 25_000;

/// Pre-commit dialogue interruption snapshot returned when newer relevant speech or a pending
/// tail arrived after the Brain's current inference step began.
pub(super) struct DialogueInterrupt {
    pub(super) utterances: Vec<Utterance>,
    pub(super) pending: bool,
}

/// Per-Body monotonic dialogue watermark state synchronized causally with `bot_talk` (`enqueued_seq`),
/// `BeforeInfer`, and concurrent Brain tool batches (`active_brain_calls`).
#[derive(Debug, Default)]
pub(super) struct DialogueWatermarkState {
    pub(super) latest_seq: u64,
    pub(super) latest_relevant_seq: u64,
    pub(super) enqueued_seq: u64,
    pub(super) brain_seen_seq: u64,
    pub(super) deferred_seen_seq: u64,
    pub(super) active_brain_calls: usize,
    pub(super) pending: bool,
    pub(super) pending_since_ms: Option<i64>,
    pub(super) recent_relevant: VecDeque<Utterance>,
}

impl DialogueWatermarkState {
    pub(super) fn record_batch(&mut self, lines: &[Utterance], pending: bool, now_ms: i64) -> u64 {
        let mut max_seq = 0_u64;
        for line in lines {
            max_seq = max_seq.max(line.sequence);
            self.latest_seq = self.latest_seq.max(line.sequence);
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
        max_seq
    }

    pub(super) fn observe_detached(&mut self, lines: &[Utterance]) {
        for line in lines {
            self.latest_seq = self.latest_seq.max(line.sequence);
        }
        self.latest_relevant_seq = self.latest_relevant_seq.max(self.latest_seq);
        self.enqueued_seq = self.enqueued_seq.max(self.latest_seq);
        self.brain_seen_seq = self.brain_seen_seq.max(self.latest_seq);
        self.deferred_seen_seq = self.deferred_seen_seq.max(self.latest_seq);
        self.pending = false;
        self.pending_since_ms = None;
        self.recent_relevant.clear();
    }

    pub(super) fn mark_enqueued(&mut self, max_seq: u64) {
        self.enqueued_seq = self.enqueued_seq.max(max_seq);
    }

    pub(super) fn on_before_infer(&mut self) {
        if self.active_brain_calls == 0 {
            self.brain_seen_seq = self
                .brain_seen_seq
                .max(self.enqueued_seq)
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
        let baseline = self.latest_seq;
        self.latest_relevant_seq = baseline;
        self.enqueued_seq = baseline;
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
    pub(super) last_used_cerebellum_id: Option<String>,
    pub(super) remote_session_id: String,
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
    /// `body.control_ack` and bumped on connection reset so `finalize_halt` can await Body-side
    /// control application without racing subsequent domain tool invocations.
    pub(super) control_ack_tx: watch::Sender<(u64, u64)>,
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
    pub(super) active_mutating_tools: BTreeSet<u64>,
    pub(super) pre_tool_state: Option<SessionState>,
    /// Turn-scoped yield deadline after a mutating Brain tool finishes so System-1 does not hijack
    /// control mid-turn between consecutive Brain tool calls, while automatically resuming on
    /// `BotStatusChanged(Idle|Failed|Cancelled)`, `set_directive`, or deadline expiry.
    pub(super) brain_turn_yield_until_ms: Option<i64>,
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
            last_used_cerebellum_id: None,
            directive_revision: 0,
            directive: None,
            is_default_activity: false,
            step_sequence: 0,
            execute_sequence: 0,
            control_revision: 0,
            control_ack_tx: watch::channel((0, 0)).0,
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
            active_mutating_tools: BTreeSet::new(),
            pre_tool_state: None,
            brain_turn_yield_until_ms: None,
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
        self.active_mutating_tools.clear();
        self.pre_tool_state = None;
        self.brain_turn_yield_until_ms = None;
        for (_, tok) in cancels {
            tok.cancel();
        }
    }

    pub(super) fn start_default_activity(&mut self, intent: &str, now: i64) -> bool {
        if self.is_safety_locked()
            || self.state != SessionState::ReadyIdle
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
        self.state = SessionState::CerebellumActive;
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
        self.state = next_state;
        self.brain_turn_yield_until_ms = None;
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
        let next_conn_gen = self.control_ack_tx.borrow().1.saturating_add(1);
        let _ = self.control_ack_tx.send((0, next_conn_gen));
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
            .last_used_cerebellum_id
            .clone()
            .map(|cid| (cid, self.remote_session_id.clone()));
        (reset, Arc::clone(&self.perception_slot))
    }

    /// Releases an active Turn-Scoped Brain Yield once no mutating Brain tools remain in-flight
    /// and either the Brain turn ended (`force == true`) or the safety ceiling elapsed.
    /// Returns `true` when the session transitioned back into `CerebellumActive`.
    pub(super) fn release_brain_turn_yield_if_ready(&mut self, now_ms: i64, force: bool) -> bool {
        let Some(until_ms) = self.brain_turn_yield_until_ms else {
            return false;
        };
        if !self.active_mutating_tools.is_empty() {
            return false;
        }
        if !force && now_ms < until_ms {
            return false;
        }
        self.brain_turn_yield_until_ms = None;
        if self.state != SessionState::BrainToolActive {
            return false;
        }
        let prev = self.pre_tool_state.take();
        let resume_cerebellum = self.directive.is_some()
            && !self.is_safety_locked()
            && (prev == Some(SessionState::CerebellumActive)
                || self.last_used_cerebellum_id.is_some());
        self.state = if resume_cerebellum {
            SessionState::CerebellumActive
        } else {
            self.idle_or_locked_state()
        };
        self.state == SessionState::CerebellumActive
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

/// RAII guard guaranteeing `active_tool_cancels`, `active_mutating_tools`, and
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
        if let Some(session) = sessions.get_mut(&self.body_id) {
            session.active_tool_cancels.remove(&self.tool_token_id);
            session
                .active_tool_cancels
                .retain(|_, tok| !tok.is_cancelled());
            if self.suspends_cerebellum {
                session.active_mutating_tools.remove(&self.tool_token_id);
                session
                    .active_mutating_tools
                    .retain(|id| session.active_tool_cancels.contains_key(id));
                if session.state == SessionState::BrainToolActive
                    && session.active_mutating_tools.is_empty()
                {
                    let should_resume_cerebellum = session.directive.is_some()
                        && !session.is_safety_locked()
                        && (session.pre_tool_state == Some(SessionState::CerebellumActive)
                            || session.last_used_cerebellum_id.is_some());
                    if should_resume_cerebellum {
                        if self.invocation_channel == InvocationChannel::CliBridge
                            || session.bot_turn_active == Some(false)
                        {
                            // CLI bridge or out-of-turn actuating call (e.g. `om-call` inside a
                            // workspace script or watcher): resume System-1 immediately instead of
                            // holding a 25s turn-scoped yield waiting for a BotStatusChanged(Idle)
                            // that may not arrive.
                            session.pre_tool_state = None;
                            session.brain_turn_yield_until_ms = None;
                            session.state = SessionState::CerebellumActive;
                            session.perception_slot.wake();
                        } else {
                            // Hold a Turn-Scoped Yield until `BotStatusChanged(Idle|Failed|Cancelled)`,
                            // a fresh `set_directive`, or the safety cap elapses so S1 never hijacks
                            // control mid-turn while always resuming automatically once Brain finishes.
                            session.brain_turn_yield_until_ms =
                                Some(now_ms.saturating_add(BRAIN_TURN_YIELD_CAP_MS));
                            session.perception_slot.wake();
                        }
                    } else {
                        session.pre_tool_state = None;
                        session.brain_turn_yield_until_ms = None;
                        session.state = session.idle_or_locked_state();
                    }
                }
            }
        }
    }
}
