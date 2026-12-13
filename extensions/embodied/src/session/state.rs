// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Session state structures (`BodySession`, `ControlTickContext`, `ToolLeaseGuard`, and
//! persisted `SavedWorkRecord`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use proto::BotId;
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::body::BodyConnectionHandle;
use crate::cerebellum::ResolvedCerebellum;
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{BodyHandshake, CerebellumTrajectoryRun, Directive, SessionState};
use crate::session::control_loop::LatestPerceptionSlot;
use crate::session::escalation::EscalationGate;
use crate::session::hysteresis::{CommittedAxisValue, HysteresisPolicy};
use crate::session::recorder::SessionRecorder;

/// Snapshot passed to a single control-loop tick so zero locks are held across remote HTTP RTT.
pub(crate) struct ControlTickContext {
    pub(crate) directive: Directive,
    pub(crate) handshake: BodyHandshake,
    pub(crate) resolved: ResolvedCerebellum,
    pub(crate) handle: BodyConnectionHandle,
    pub(crate) hysteresis: HysteresisPolicy,
    pub(crate) runtime_cfg: EmbodiedRuntimeConfig,
    pub(crate) step_sequence: u64,
    pub(crate) remote_session_id: String,
    pub(crate) step_cancel: CancelToken,
    pub(crate) rtc_frozen_prefix: Vec<Vec<f32>>,
    pub(crate) recent_steps: Vec<CerebellumTrajectoryRun>,
    pub(crate) axis_commits: BTreeMap<String, CommittedAxisValue>,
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
    pub(super) session_cerebellum_override: Option<String>,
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
    pub(super) last_perception_sequence: u64,
    pub(super) last_perception_at_ms: Option<i64>,
    pub(super) last_summary_preview: Option<String>,
    pub(super) total_steps: u64,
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
    pub(super) next_tool_token_id: u64,
    pub(super) active_tool_cancels: BTreeMap<u64, CancelToken>,
    pub(super) active_mutating_tools: BTreeSet<u64>,
    pub(super) pre_tool_state: Option<SessionState>,
    pub(super) last_action_chunk: Option<LastDispatchedChunk>,
    pub(super) axis_commits: BTreeMap<String, CommittedAxisValue>,
    pub(super) escalation_gate: EscalationGate,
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
            session_cerebellum_override: None,
            last_used_cerebellum_id: None,
            directive_revision: 0,
            directive: None,
            is_default_activity: false,
            step_sequence: 0,
            execute_sequence: 0,
            control_revision: 0,
            last_perception_sequence: 0,
            last_perception_at_ms: None,
            last_summary_preview: None,
            total_steps: 0,
            stale_dropped_steps: 0,
            total_escalations: 0,
            hold_reason: None,
            human_takeover_realtime_session_id: None,
            human_takeover_floor_epoch: None,
            active_step_cancel: CancelToken::new(),
            next_tool_token_id: 1,
            active_tool_cancels: BTreeMap::new(),
            active_mutating_tools: BTreeSet::new(),
            pre_tool_state: None,
            last_action_chunk: None,
            axis_commits: BTreeMap::new(),
            escalation_gate: EscalationGate::default(),
            recorder: SessionRecorder::new(trace_capacity),
            perception_slot: Arc::new(LatestPerceptionSlot::new()),
        }
    }

    /// Returns `true` when either the operator safety lock or Body local interlock is engaged.
    #[inline]
    pub(super) const fn is_safety_locked(&self) -> bool {
        self.operator_safety_locked || self.body_safety_locked
    }

    /// Returns `true` when the active directive or session explicitly disables Cerebellum (`"none"`).
    pub(super) fn is_cerebellum_disabled_override(&self) -> bool {
        self.directive
            .as_ref()
            .and_then(|d| d.cerebellum_override.as_deref())
            .or(self.session_cerebellum_override.as_deref())
            .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("none"))
    }

    pub(super) fn cancel_in_flight_step(&mut self) {
        self.active_step_cancel.cancel();
        self.active_step_cancel = CancelToken::new();
        self.last_action_chunk = None;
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
            cerebellum_override: None,
            ttl_secs: None,
            created_at_ms: now,
            expires_at_ms: None,
        });
        self.is_default_activity = true;
        self.state = SessionState::CerebellumActive;
        self.axis_commits.clear();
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
            self.directive = None;
            self.is_default_activity = false;
        }
        self.directive_revision = self.directive_revision.saturating_add(1);
        self.state = next_state;
        self.axis_commits.clear();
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
        self.last_perception_sequence = 0;
        self.cancel_in_flight_step();
        self.cancel_all_tools();
        self.directive = None;
        self.is_default_activity = false;
        self.axis_commits.clear();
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

/// RAII guard guaranteeing `active_tool_cancels`, `active_mutating_tools`, and
/// `SessionState::BrainToolActive` are released on normal completion, error, or future drop.
pub(super) struct ToolLeaseGuard<'a> {
    pub(super) sessions: &'a RwLock<BTreeMap<String, BodySession>>,
    pub(super) body_id: String,
    pub(super) tool_token_id: u64,
    pub(super) is_mutating: bool,
}

impl Drop for ToolLeaseGuard<'_> {
    fn drop(&mut self) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(&self.body_id) {
            session.active_tool_cancels.remove(&self.tool_token_id);
            session
                .active_tool_cancels
                .retain(|_, tok| !tok.is_cancelled());
            if self.is_mutating {
                session.active_mutating_tools.remove(&self.tool_token_id);
                session
                    .active_mutating_tools
                    .retain(|id| session.active_tool_cancels.contains_key(id));
                if session.state == SessionState::BrainToolActive
                    && session.active_mutating_tools.is_empty()
                {
                    let prev = session.pre_tool_state.take();
                    let resume_cerebellum = session.directive.is_some()
                        && !session.is_safety_locked()
                        && !session.is_cerebellum_disabled_override()
                        && (prev == Some(SessionState::CerebellumActive)
                            || session.last_used_cerebellum_id.is_some());
                    session.state = if resume_cerebellum {
                        SessionState::CerebellumActive
                    } else {
                        session.idle_or_locked_state()
                    };
                    if session.state == SessionState::CerebellumActive {
                        session.perception_slot.wake();
                    }
                }
            }
        }
    }
}
