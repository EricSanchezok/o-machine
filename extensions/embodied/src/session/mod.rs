// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-neutral dual-brain [`SessionCoordinator`]:
//! - Exclusive `1 Body -> max 1 Bot` write lease (`1 Bot -> N Bodies`).
//! - Explicit safety lock (`SafetyLocked <-> ReadyIdle`) driven strictly by Body's
//!   `require_safety_unlock` declaration or operator override.
//! - Monotonic `directive_revision`, single-in-flight control loop orchestration, and S1/S2
//!   arbitration with immediate `CancelToken` preemption on `Emergency` or `PausedByHuman`.
//! - `< 1 ms` KV-cache-safe `BeforeInfer` telemetry formatter wrapped strictly in
//!   `<untrusted_body_telemetry body="...">`.
//! - Deterministic cleanup on `BotStatus::Closed`, `Signal::TokenRevoked`, and `realtime` Floor
//!   Control signals.

pub(crate) mod control_loop;
pub(crate) mod escalation;
pub(crate) mod hysteresis;
pub(crate) mod recorder;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, RwLock};

use proto::actor::Actor;
use proto::capability::{encode_remote_capability_name, namespace_remote_group};
use proto::event::Part;
use proto::time::format_utc_rfc3339;
use proto::{BotId, CapabilityOutput, Value};
use sdk::CancelToken;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::body::{BodyConnectionHandle, BodyRegistry, ToolProgressSender};
use crate::cerebellum::{CerebellumRegistry, ResolvedCerebellum};
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{
    ActionMode, BodyControlCommand, BodyControlMode, BodyEvent, BodyExecuteAck, BodyHandshake,
    BodyOutboundEnvelope, BodyPerceptionFrame, BodyProjectionContext, BodySenseRpcResponse,
    BodySpec, CerebellumConfidence, CerebellumEscalation, CerebellumMediaFrame,
    CerebellumStepRequest, CerebellumStepResponse, DEFAULT_EMBODIED_GROUP, Directive,
    EmbodiedEmergencySource, EmbodiedError, EmbodiedSafetyLockChangedSignal, EmbodiedSenseFrame,
    EmbodiedSessionChangeKind, EmbodiedSessionChangedSignal, EmbodiedSessionEmergencySignal,
    EmbodiedSessionEscalatedSignal, EscalationUrgency, HysteresisDecisionKind,
    MAX_BEFORE_INFER_BYTES, MAX_UNTRUSTED_TEXT_BYTES, Result, SIGNAL_SUFFIX_SESSION_CHANGED,
    SIGNAL_SUFFIX_SESSION_EMERGENCY, SIGNAL_SUFFIX_SESSION_ESCALATED,
    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED, STATE_PREFIX_WORK, SessionListRequest,
    SessionSnapshot, SessionState, SessionTraceEntry, SessionTraceResponse, SetDirectiveToolArgs,
    TOOL_ATTACH, sanitize_untrusted_text, validate_identifier, wrap_untrusted_body_telemetry,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::session::control_loop::{LatestPerceptionSlot, spawn_body_control_loop};
use crate::session::escalation::{EscalationDecision, EscalationGate, EscalationGateConfig};
use crate::session::hysteresis::HysteresisPolicy;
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
}

struct LastDispatchedChunk {
    dispatched_at_ms: i64,
    dt_ms: u32,
    steps: Vec<Vec<f32>>,
    last_latency_ms: u64,
}

struct BodySession {
    state: SessionState,
    bound_bot_id: Option<BotId>,
    safety_locked: bool,
    session_cerebellum_override: Option<String>,
    last_used_cerebellum_id: Option<String>,
    remote_session_id: String,
    directive_revision: u64,
    directive: Option<Directive>,
    /// `true` when `directive` was synthesized from `BodyHandshake.default_activity` rather than
    /// explicitly authored by a Brain `set_directive` call (default idle activity is never saved as
    /// interrupted work across reconnects).
    is_default_activity: bool,
    step_sequence: u64,
    execute_sequence: u64,
    control_revision: u64,
    last_perception_sequence: u64,
    last_perception_at_ms: Option<i64>,
    last_summary_preview: Option<String>,
    total_steps: u64,
    stale_dropped_steps: u64,
    total_escalations: u64,
    hold_reason: Option<String>,
    /// Owning `om-ext-realtime` session ID when `PausedByHuman` was entered from a realtime
    /// Floor Control signal (`None` for hardware `BodyEvent::HumanTakeover` or operator e-stop).
    human_takeover_realtime_session_id: Option<String>,
    /// Monotonic `floor.lease_epoch` of the active realtime floor takeover (guards against
    /// out-of-order release signals).
    human_takeover_floor_epoch: Option<u64>,
    active_step_cancel: CancelToken,
    next_tool_token_id: u64,
    active_tool_cancels: BTreeMap<u64, CancelToken>,
    active_mutating_tools: BTreeSet<u64>,
    pre_tool_state: Option<SessionState>,
    last_action_chunk: Option<LastDispatchedChunk>,
    escalation_gate: EscalationGate,
    recorder: SessionRecorder,
    perception_slot: Arc<LatestPerceptionSlot>,
}

impl BodySession {
    fn new(body_id: &str, trace_capacity: usize, now_ms: i64) -> Self {
        Self {
            remote_session_id: format!("sess_{body_id}_{now_ms}"),
            state: SessionState::Detached,
            bound_bot_id: None,
            safety_locked: false,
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
            escalation_gate: EscalationGate::default(),
            recorder: SessionRecorder::new(trace_capacity),
            perception_slot: Arc::new(LatestPerceptionSlot::new()),
        }
    }

    fn cancel_in_flight_step(&mut self) {
        self.active_step_cancel.cancel();
        self.active_step_cancel = CancelToken::new();
        self.last_action_chunk = None;
    }

    fn compute_rtc_frozen_prefix(&self, now_ms: i64) -> Vec<Vec<f32>> {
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

    fn cancel_all_tools(&mut self) {
        let cancels = std::mem::take(&mut self.active_tool_cancels);
        self.active_mutating_tools.clear();
        self.pre_tool_state = None;
        for (_, tok) in cancels {
            tok.cancel();
        }
    }

    fn start_default_activity(&mut self, intent: &str, now: i64) {
        if self.safety_locked
            || self.state != SessionState::ReadyIdle
            || self.bound_bot_id.is_none()
        {
            return;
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
        self.escalation_gate.reset_for_new_directive();
    }

    const fn idle_or_locked_state(&self) -> SessionState {
        if self.safety_locked {
            SessionState::SafetyLocked
        } else {
            SessionState::ReadyIdle
        }
    }

    /// Cancels in-flight actuation (and optionally domain tools + active directive), bumps
    /// `directive_revision`, transitions to `next_state`, and optionally records `hold_reason`.
    fn halt_actuation(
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
        self.human_takeover_realtime_session_id = None;
        self.human_takeover_floor_epoch = None;
        if hold_reason.is_some() {
            self.hold_reason = hold_reason;
        }
        self.directive_revision
    }
}

enum KnownLabel<'a> {
    Unknown,
    Observed(Option<&'a str>),
}

fn bodies_bound_to_bot(sessions: &BTreeMap<String, BodySession>, bot_id: &BotId) -> Vec<String> {
    sessions
        .iter()
        .filter(|(_, s)| s.bound_bot_id.as_ref() == Some(bot_id))
        .map(|(id, _)| id.clone())
        .collect()
}

type TakeoverTransition = (
    bool,
    Option<BodyControlCommand>,
    Option<BotId>,
    SessionState,
);

fn apply_human_takeover_activate(
    session: &mut BodySession,
    holder: Option<&str>,
    realtime_origin: Option<(&str, Option<u64>)>,
) -> Option<TakeoverTransition> {
    if matches!(
        session.state,
        SessionState::EmergencyHold | SessionState::Detached
    ) {
        return None;
    }
    let reason = format!("human takeover by {}", holder.unwrap_or("operator"));
    if session.state == SessionState::PausedByHuman {
        match realtime_origin {
            None => {
                // Hardware takeover takes authoritative precedence over a realtime floor pause so
                // a subsequent realtime release cannot clear it.
                session.human_takeover_realtime_session_id = None;
                session.human_takeover_floor_epoch = None;
                session.hold_reason = Some(reason);
            }
            Some((rt_sid, epoch)) => {
                let cur_rt_sid = session.human_takeover_realtime_session_id.as_deref()?;
                if let (Some(sig_ep), Some(cur_ep)) = (epoch, session.human_takeover_floor_epoch)
                    && cur_rt_sid == rt_sid
                    && sig_ep < cur_ep
                {
                    return None;
                }
                session.human_takeover_realtime_session_id = Some(rt_sid.to_owned());
                session.human_takeover_floor_epoch = epoch;
                session.hold_reason = Some(reason);
            }
        }
        return Some((false, None, session.bound_bot_id.clone(), session.state));
    }

    let rev = session.halt_actuation(
        SessionState::PausedByHuman,
        true,
        false,
        Some(reason.clone()),
    );
    if let Some((rt_sid, epoch)) = realtime_origin {
        session.human_takeover_realtime_session_id = Some(rt_sid.to_owned());
        session.human_takeover_floor_epoch = epoch;
    }
    let cmd = BodyControlCommand {
        mode: BodyControlMode::Manual,
        directive_revision: rev,
        reason,
    };
    Some((true, Some(cmd), session.bound_bot_id.clone(), session.state))
}

fn apply_human_takeover_release(
    session: &mut BodySession,
    req_unlock: bool,
    realtime_origin: Option<(&str, Option<u64>)>,
) -> Option<TakeoverTransition> {
    if session.state != SessionState::PausedByHuman {
        return None;
    }
    if let Some((rt_sid, sig_epoch)) = realtime_origin {
        if session.human_takeover_realtime_session_id.as_deref() != Some(rt_sid) {
            return None;
        }
        if let (Some(sig_ep), Some(cur_ep)) = (sig_epoch, session.human_takeover_floor_epoch)
            && sig_ep < cur_ep
        {
            return None;
        }
    }
    session.safety_locked = req_unlock;
    session.hold_reason = None;
    session.human_takeover_realtime_session_id = None;
    session.human_takeover_floor_epoch = None;
    session.state = if session.bound_bot_id.is_none() {
        SessionState::Detached
    } else {
        session.idle_or_locked_state()
    };
    session.directive_revision = session.directive_revision.saturating_add(1);
    let command = BodyControlCommand {
        mode: if session.safety_locked {
            BodyControlMode::SafetyLock
        } else {
            BodyControlMode::Release
        },
        directive_revision: session.directive_revision,
        reason: "Manual control released".to_owned(),
    };
    Some((
        true,
        Some(command),
        session.bound_bot_id.clone(),
        session.state,
    ))
}

struct CapturedBodySense {
    perception: BodyPerceptionFrame,
    frames: Vec<EmbodiedSenseFrame>,
    media_parts: Vec<Part>,
    missing_frames: Vec<String>,
}

struct LoopTaskHandle {
    cancel: CancelToken,
    join: JoinHandle<()>,
}

const DIALOGUE_QUEUE_CAPACITY: usize = 32;
const MAX_DIALOGUE_LINES_PER_BATCH: usize = 12;
const MAX_DIALOGUE_LINE_BYTES: usize = 4_096;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedWorkRecord {
    owner: BotId,
    directive: Directive,
}

struct DialogueDelivery {
    bot_id: BotId,
    body_id: String,
    batch_id: String,
    text: String,
}

struct DialogueWorkerHandle {
    tx: mpsc::Sender<DialogueDelivery>,
    cancel: CancelToken,
    join: JoinHandle<()>,
}

/// RAII guard guaranteeing `active_tool_cancels`, `active_mutating_tools`, and
/// `SessionState::BrainToolActive` are released on normal completion, error, or future drop.
struct ToolLeaseGuard<'a> {
    sessions: &'a RwLock<BTreeMap<String, BodySession>>,
    body_id: String,
    tool_token_id: u64,
    is_mutating: bool,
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

/// Coordinates all Body sessions, leases, safety locks, S1/S2 arbitration, and `BeforeInfer`
/// telemetry projection.
pub(crate) struct SessionCoordinator {
    host: Arc<dyn EmbodiedHostPort>,
    bodies: Arc<BodyRegistry>,
    cerebellums: Arc<CerebellumRegistry>,
    runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
    sessions: RwLock<BTreeMap<String, BodySession>>,
    loop_tasks: Mutex<BTreeMap<String, LoopTaskHandle>>,
    dialogue_workers: RwLock<BTreeMap<String, DialogueWorkerHandle>>,
    pending_execute_acks: Mutex<BTreeMap<(String, u64), oneshot::Sender<BodyExecuteAck>>>,
}

impl std::fmt::Debug for SessionCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("SessionCoordinator")
            .field("session_count", &count)
            .finish_non_exhaustive()
    }
}

impl SessionCoordinator {
    #[must_use]
    pub(crate) fn new(
        host: Arc<dyn EmbodiedHostPort>,
        bodies: Arc<BodyRegistry>,
        cerebellums: Arc<CerebellumRegistry>,
        runtime_config: Arc<RwLock<EmbodiedRuntimeConfig>>,
    ) -> Self {
        Self {
            host,
            bodies,
            cerebellums,
            runtime_config,
            sessions: RwLock::new(BTreeMap::new()),
            loop_tasks: Mutex::new(BTreeMap::new()),
            dialogue_workers: RwLock::new(BTreeMap::new()),
            pending_execute_acks: Mutex::new(BTreeMap::new()),
        }
    }

    /// Registers a waiter for the Body's `body.execute_ack` matching `(body_id, sequence)`.
    pub(crate) async fn register_execute_ack(
        &self,
        body_id: &str,
        sequence: u64,
    ) -> oneshot::Receiver<BodyExecuteAck> {
        let (tx, rx) = oneshot::channel();
        self.pending_execute_acks
            .lock()
            .await
            .insert((body_id.to_owned(), sequence), tx);
        rx
    }

    /// Resolves any pending `body.execute_ack` waiter for `(body_id, ack.sequence)`.
    pub(crate) async fn complete_execute_ack(&self, body_id: &str, ack: BodyExecuteAck) {
        if let Some(tx) = self
            .pending_execute_acks
            .lock()
            .await
            .remove(&(body_id.to_owned(), ack.sequence))
        {
            let _ = tx.send(ack);
        }
    }

    /// Cleans up a timed-out or cancelled `body.execute_ack` waiter.
    pub(crate) async fn cancel_pending_execute_ack(&self, body_id: &str, sequence: u64) {
        self.pending_execute_acks
            .lock()
            .await
            .remove(&(body_id.to_owned(), sequence));
    }

    async fn clear_execute_acks_for_body(&self, body_id: &str) {
        self.pending_execute_acks
            .lock()
            .await
            .retain(|(bid, _), _| bid != body_id);
    }

    /// Returns current Unix milliseconds from the host clock.
    #[inline]
    #[must_use]
    pub(crate) fn now_ms(&self) -> i64 {
        self.host.now_ms()
    }

    /// Returns count of sessions currently bound to a Bot (`state != Detached`).
    #[must_use]
    pub(crate) fn active_session_count(&self) -> usize {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|s| s.bound_bot_id.is_some())
            .count()
    }

    /// Updates trace ring buffer capacities after hot config reload.
    pub(crate) fn on_config_reloaded(&self) {
        let cap = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .trace_ring_capacity;
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for s in sessions.values_mut() {
            s.recorder.set_capacity(cap);
        }
    }

    /// Ensures a Body's session record and single-in-flight control loop exist when connected.
    pub(crate) async fn ensure_session_loop(self: &Arc<Self>, body_id: &str) {
        let slot = {
            let cap = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_ring_capacity;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = sessions
                .entry(body_id.to_owned())
                .or_insert_with(|| BodySession::new(body_id, cap, now_ms));
            Arc::clone(&entry.perception_slot)
        };

        let mut tasks = self.loop_tasks.lock().await;
        if !tasks.contains_key(body_id) {
            let cancel = CancelToken::new();
            let join =
                spawn_body_control_loop(body_id.to_owned(), Arc::clone(self), slot, cancel.clone());
            tasks.insert(body_id.to_owned(), LoopTaskHandle { cancel, join });
        }
    }

    // Only the former owner may be notified. A stored intent never restores an
    // actuator lease, a target reference, a command, or a previous permission.
    async fn persist_active_work(&self, body_id: &str) -> Result<()> {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        let record = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get(body_id).and_then(|session| {
                if session.safety_locked
                    || session.is_default_activity
                    || !matches!(
                        session.state,
                        SessionState::CerebellumActive
                            | SessionState::BrainToolActive
                            | SessionState::ReadyIdle
                    )
                {
                    return None;
                }
                let owner = session.bound_bot_id.clone()?;
                let directive = session.directive.clone()?;
                Some(SavedWorkRecord { owner, directive })
            })
        };
        if let Some(record) = record {
            let payload = serde_json::to_value(&record).map_err(|err| {
                EmbodiedError::Internal(format!("failed to serialize saved work record: {err}"))
            })?;
            self.host.state_set(&key, payload).await
        } else {
            self.host.state_delete(&key).await
        }
    }

    async fn clear_saved_work(&self, body_id: &str) {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        if let Err(error) = self.host.state_delete(&key).await {
            warn!(%body_id, %error, "could not clear saved work record");
        }
    }

    pub(crate) async fn notify_interrupted_work(&self, body_id: &str) -> Result<()> {
        let key = format!("{STATE_PREFIX_WORK}{body_id}");
        let Some(raw) = self.host.state_get(&key).await? else {
            return Ok(());
        };
        let Ok(record) = serde_json::from_value::<SavedWorkRecord>(raw) else {
            warn!(%body_id, "deleting corrupt saved work record");
            let _ = self.host.state_delete(&key).await;
            return Ok(());
        };
        let now_ms = self.now_ms();
        if record
            .directive
            .expires_at_ms
            .is_some_and(|end| end <= now_ms)
        {
            let _ = self.host.state_delete(&key).await;
            return Ok(());
        }
        let snap = self.snapshot_for_body(body_id);
        if snap.safety_locked
            || !matches!(snap.state, SessionState::Detached | SessionState::ReadyIdle)
            || snap
                .bound_bot_id
                .as_ref()
                .is_some_and(|id| *id != record.owner)
        {
            return Ok(());
        }
        let rules_text = if record.directive.rules.is_empty() {
            "none".to_owned()
        } else {
            sanitize_untrusted_text(&record.directive.rules.join(" / "), 960)
        };
        let text = format!(
            "Connection restored for {body_id}. An earlier activity was interrupted. Check the current agreement, identity, surroundings and any effects before continuing. Rejoin only if still authorized. Respect later corrections and stops. Previous activity: {}. Constraints: {}.",
            sanitize_untrusted_text(&record.directive.intent, 640),
            rules_text,
        );
        self.host
            .bot_talk(
                &record.owner,
                vec![Part::text(text)],
                proto::event::Priority::Normal,
                Some(format!(
                    "embodied:interrupted_work:{body_id}:{}",
                    record.directive.created_at_ms
                )),
            )
            .await?;
        // Consume the interrupted-work record once notified so subsequent reconnects never spam.
        let _ = self.host.state_delete(&key).await;
        Ok(())
    }

    /// Reassert a hold on a new transport. A reconnect is never a release.
    pub(crate) async fn sync_control_hold(&self, body_id: &str) -> Result<()> {
        let (directive_revision, state) = self.current_revision_and_state(body_id);
        let mode = match state {
            SessionState::SafetyLocked => BodyControlMode::SafetyLock,
            SessionState::EmergencyHold => BodyControlMode::EmergencyHold,
            SessionState::PausedByHuman => BodyControlMode::Manual,
            _ => return Ok(()),
        };
        if let Some(handle) = self.bodies.connection_handle(body_id) {
            handle
                .control(BodyControlCommand {
                    mode,
                    directive_revision,
                    reason: "Control remains suspended".into(),
                })
                .await?;
        }
        Ok(())
    }

    async fn publish_projection_context(&self, body_id: &str) -> Result<()> {
        if self
            .bodies
            .handshake(body_id)
            .is_none_or(|h| !h.supports_projection_context)
        {
            return Ok(());
        }
        let context = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .and_then(|session| session.directive.as_ref().map(BodyProjectionContext::from));
        if let (Some(handle), Some(context)) = (self.bodies.connection_handle(body_id), context) {
            handle
                .send(BodyOutboundEnvelope::ProjectionContext(context))
                .await?;
        }
        Ok(())
    }

    pub(crate) fn confirm_control(
        &self,
        body_id: &str,
        directive_revision: u64,
        control_revision: u64,
        held: bool,
    ) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(body_id) {
            if control_revision < session.control_revision {
                return;
            }
            session.control_revision = control_revision;
            if held
                && directive_revision == session.directive_revision
                && !matches!(
                    session.state,
                    SessionState::PausedByHuman
                        | SessionState::EmergencyHold
                        | SessionState::SafetyLocked
                )
            {
                session.safety_locked = true;
                session.halt_actuation(
                    SessionState::SafetyLocked,
                    true,
                    true,
                    Some("Local interlock active".into()),
                );
            }
        }
    }

    pub(crate) fn control_revision(&self, body_id: &str) -> Option<u64> {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map(|session| session.control_revision)
    }

    /// Pushes an incoming atomic `BodyPerceptionFrame` into the Body's Latest-Wins slot and
    /// updates its lightweight `< 1 ms` `BeforeInfer` preview cache.
    pub(crate) async fn on_perception(&self, body_id: &str, frame: BodyPerceptionFrame) {
        let preview = sanitize_untrusted_text(&frame.summary_text, 240);
        let slot = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(body_id) else {
                return;
            };
            if frame.control_revision < session.control_revision {
                return;
            }
            session.control_revision = frame.control_revision;
            session.last_perception_sequence = frame.sequence;
            session.last_perception_at_ms = Some(frame.timestamp_ms);
            session.last_summary_preview = Some(preview);
            Arc::clone(&session.perception_slot)
        };
        slot.push(frame).await;
    }

    /// Handles Body disconnect: cancels any in-flight step and resets remote stateful session,
    /// pausing active Cerebellum execution cleanly while preserving lease and any persisted
    /// interrupted-work record for reconnect recovery (never replaying the old directive automatically).
    pub(crate) async fn on_body_disconnected(&self, body_id: &str) {
        let (existed, reset_info) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = sessions.get_mut(body_id) {
                session.control_revision = 0;
                session.last_perception_sequence = 0;
                session.cancel_in_flight_step();
                session.cancel_all_tools();
                session.directive = None;
                session.is_default_activity = false;
                session.directive_revision = session.directive_revision.saturating_add(1);
                if matches!(
                    session.state,
                    SessionState::CerebellumActive | SessionState::BrainToolActive
                ) {
                    session.state = session.idle_or_locked_state();
                }
                let reset = session
                    .last_used_cerebellum_id
                    .clone()
                    .map(|cid| (cid, session.remote_session_id.clone()));
                (true, reset)
            } else {
                (false, None)
            }
        };
        self.clear_execute_acks_for_body(body_id).await;
        if let Some((cid, sid)) = reset_info {
            self.cerebellums.reset_session(&cid, &sid).await;
        }
        if existed {
            self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Disconnected)
                .await;
        }
    }

    /// Removes session state and stops the per-Body control loop (called on `embodied.body.remove`).
    pub(crate) async fn remove_body_session(&self, body_id: &str) {
        self.clear_saved_work(body_id).await;
        self.stop_dialogue_worker(body_id).await;
        self.clear_execute_acks_for_body(body_id).await;
        let prev_bot = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.remove(body_id).and_then(|mut s| {
                s.cancel_in_flight_step();
                s.cancel_all_tools();
                s.bound_bot_id
            })
        };
        if let Some(bot_id) = prev_bot {
            self.sync_bot_body_label(&bot_id, KnownLabel::Unknown).await;
        }
        if let Some(task) = self.loop_tasks.lock().await.remove(body_id) {
            task.cancel.cancel();
            let _ = task.join.await;
        }
    }

    /// Attaches specialist `bot_id` as the exclusive write lease holder for `body_id` (falling
    /// back to Bot label `ext:embodied:body` when `explicit_body_id` is omitted).
    pub(crate) async fn attach(
        self: &Arc<Self>,
        bot_id: &BotId,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        cerebellum_id: Option<String>,
    ) -> Result<SessionSnapshot> {
        let body_id_owned = explicit_body_id
            .or(label_body_id)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EmbodiedError::InvalidArgument(
                    "body_id is required (pass body_id or set Bot label 'ext:embodied:body')"
                        .to_owned(),
                )
            })?
            .to_owned();
        let body_id = body_id_owned.as_str();
        validate_identifier(body_id, "body")?;
        let body_spec = self
            .bodies
            .get_spec(body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;
        if !self.bodies.is_online(body_id) {
            return Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is currently offline"
            )));
        }
        let handshake = self.bodies.handshake(body_id).ok_or_else(|| {
            EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' has not completed handshake"
            ))
        })?;

        // Validate optional session cerebellum override eagerly.
        let normalized_override = cerebellum_id
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        if let Some(ref cid) = normalized_override
            && !cid.eq_ignore_ascii_case("none")
        {
            let _ = self.cerebellums.validate_binding(&handshake, cid)?;
        }

        let require_unlock = self.effective_require_safety_unlock(&body_spec, &handshake);
        self.ensure_session_loop(body_id).await;

        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(body_id).ok_or_else(|| {
                EmbodiedError::Internal("session missing after ensure".to_owned())
            })?;

            if let Some(ref existing_bot) = session.bound_bot_id
                && existing_bot != bot_id
            {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{body_id}' is already leased exclusively by bot '{existing_bot}'"
                )));
            }

            let is_new_lease = session.bound_bot_id.is_none();
            session.bound_bot_id = Some(bot_id.clone());
            session.session_cerebellum_override = normalized_override;
            if is_new_lease {
                session.safety_locked = require_unlock;
                session.state = session.idle_or_locked_state();
                session.hold_reason = None;
                session.directive = None;
                session.directive_revision = session.directive_revision.saturating_add(1);
                session.escalation_gate.reset_for_new_directive();
                session.remote_session_id = format!("sess_{body_id}_{}", self.now_ms());
                if let Some(activity) = handshake.default_activity.as_deref()
                    && session
                        .session_cerebellum_override
                        .as_ref()
                        .or(body_spec.default_cerebellum_id.as_ref())
                        .is_some_and(|id| !id.eq_ignore_ascii_case("none"))
                {
                    session.start_default_activity(activity, self.now_ms());
                }
            }
        }

        self.sync_control_hold(body_id).await?;
        self.publish_projection_context(body_id).await?;
        self.sync_bot_body_label(bot_id, KnownLabel::Observed(label_body_id))
            .await;
        self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Attached)
            .await;

        info!(bot_id = %bot_id, body_id = %body_id, require_safety_unlock = require_unlock, "Bot attached to Body");
        Ok(self.snapshot_for_body(body_id))
    }

    /// Detaches `caller_bot` (or operator force-detach when `caller_bot == None`) from a Body.
    pub(crate) async fn detach(
        &self,
        caller_bot: Option<&BotId>,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        reason: &str,
    ) -> Result<SessionSnapshot> {
        self.detach_inner(caller_bot, explicit_body_id, label_body_id, reason, true)
            .await
    }

    async fn detach_inner(
        &self,
        caller_bot: Option<&BotId>,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        reason: &str,
        sync_label: bool,
    ) -> Result<SessionSnapshot> {
        let body_id = self.resolve_target_body(caller_bot, explicit_body_id, label_body_id)?;
        let (prev_bot, rev, reset_pair) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(&body_id) else {
                return Err(EmbodiedError::NotFound(format!(
                    "no active session for body '{body_id}'"
                )));
            };
            if let Some(bot) = caller_bot
                && session.bound_bot_id.as_ref() != Some(bot)
            {
                return Err(EmbodiedError::Unauthorized(format!(
                    "bot '{bot}' does not own the lease for body '{body_id}'"
                )));
            }
            let rev = session.halt_actuation(SessionState::Detached, true, true, None);
            session.safety_locked = false;
            session.hold_reason = None;
            session.human_takeover_realtime_session_id = None;
            session.human_takeover_floor_epoch = None;
            session.session_cerebellum_override = None;
            session.escalation_gate.reset_for_new_directive();
            let prev = session.bound_bot_id.take();
            let reset = session
                .last_used_cerebellum_id
                .take()
                .map(|cid| (cid, session.remote_session_id.clone()));
            (prev, rev, reset)
        };

        if sync_label && let Some(bot_id) = prev_bot {
            let known_label = if caller_bot == Some(&bot_id) {
                KnownLabel::Observed(label_body_id)
            } else {
                KnownLabel::Unknown
            };
            self.sync_bot_body_label(&bot_id, known_label).await;
        }
        self.finalize_halt(
            &body_id,
            Some(BodyControlCommand {
                mode: BodyControlMode::SoftPause,
                directive_revision: rev,
                reason: reason.to_owned(),
            }),
            reset_pair,
        )
        .await;
        self.emit_session_changed(&body_id, EmbodiedSessionChangeKind::Detached)
            .await;

        info!(body_id = %body_id, reason = %reason, "Body session detached");
        Ok(self.snapshot_for_body(&body_id))
    }

    /// Publishes or atomically updates a `Directive` card, validating `params` against the Body's
    /// optional `directive_params_schema`, incrementing `directive_revision`, and starting the S1 loop.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn set_directive(
        &self,
        bot_id: &BotId,
        args: SetDirectiveToolArgs,
        label_body_id: Option<&str>,
    ) -> Result<SessionSnapshot> {
        if args.intent.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "set_directive requires non-empty 'intent'".to_owned(),
            ));
        }
        let body_id =
            self.resolve_target_body(Some(bot_id), args.body_id.as_deref(), label_body_id)?;
        let body_spec = self
            .bodies
            .get_spec(&body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;
        if !self.bodies.is_online(&body_id) {
            return Err(EmbodiedError::TemporarilyUnavailable(format!(
                "body '{body_id}' is offline"
            )));
        }
        let handshake = self.bodies.handshake(&body_id).ok_or_else(|| {
            EmbodiedError::TemporarilyUnavailable(format!("body '{body_id}' handshake unavailable"))
        })?;

        // Validate optional `Directive.params` against Body-declared `directive_params_schema`.
        if let Some(ref schema) = handshake.directive_params_schema {
            let validator = jsonschema::validator_for(schema).map_err(|err| {
                EmbodiedError::InvalidArgument(format!(
                    "body '{body_id}' declared invalid directive_params_schema: {err}"
                ))
            })?;
            let params_val = Value::Object(args.params.clone());
            if let Err(err) = validator.validate(&params_val) {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "directive params failed body '{body_id}' directive_params_schema: {err}"
                )));
            }
        }

        let normalized_override = args
            .cerebellum_override
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());

        let now_ms = self.now_ms();
        let expires_at_ms = args.ttl_secs.map(|ttl| {
            now_ms.saturating_add(i64::try_from(ttl.saturating_mul(1_000)).unwrap_or(i64::MAX))
        });

        let (reset_old, slot) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(&body_id).ok_or_else(|| {
                EmbodiedError::Conflict(format!("body '{body_id}' is not attached"))
            })?;

            if session.bound_bot_id.as_ref() != Some(bot_id) {
                return Err(EmbodiedError::Unauthorized(format!(
                    "bot '{bot_id}' does not own lease on body '{body_id}'"
                )));
            }
            if session.state == SessionState::SafetyLocked || session.safety_locked {
                return Err(EmbodiedError::SafetyLocked(format!(
                    "body '{body_id}' is safety-locked; ask Foreground or an operator to unlock it before starting motion"
                )));
            }
            if session.state == SessionState::PausedByHuman {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{body_id}' is PausedByHuman; wait for operator release/unlock before setting a new directive"
                )));
            }

            let next_rev = session.directive_revision.saturating_add(1);
            let directive = Directive {
                directive_revision: next_rev,
                intent: args.intent.trim().to_owned(),
                rules: args.rules,
                params: args.params,
                cerebellum_override: normalized_override,
                ttl_secs: args.ttl_secs,
                created_at_ms: now_ms,
                expires_at_ms,
            };

            // Validate resolved Cerebellum compatibility eagerly.
            let resolved = self.cerebellums.resolve_for_session(
                &body_spec,
                &handshake,
                session.session_cerebellum_override.as_deref(),
                Some(&directive),
            )?;

            let prev_cid = session.last_used_cerebellum_id.clone();
            let new_cid = resolved.as_ref().map(|r| r.spec.id.clone());
            let reset_old = match (prev_cid, &new_cid) {
                (Some(old), Some(new)) if old != *new => {
                    Some((old, session.remote_session_id.clone()))
                }
                (Some(old), None) => Some((old, session.remote_session_id.clone())),
                _ => None,
            };

            session.cancel_in_flight_step();
            session.directive_revision = next_rev;
            session.directive = Some(directive);
            session.is_default_activity = false;
            session.hold_reason = None;
            session.escalation_gate.reset_for_new_directive();
            session.last_used_cerebellum_id = new_cid;
            if session.state != SessionState::BrainToolActive {
                session.state = if resolved.is_some() {
                    SessionState::CerebellumActive
                } else {
                    SessionState::ReadyIdle
                };
            }
            (reset_old, Arc::clone(&session.perception_slot))
        };

        if let Err(error) = self.persist_active_work(&body_id).await {
            warn!(%body_id, %error, "could not persist active work record");
        }
        self.publish_projection_context(&body_id).await?;
        if let Some((old_cid, old_sid)) = reset_old {
            self.cerebellums.reset_session(&old_cid, &old_sid).await;
        }
        slot.wake();
        self.emit_session_changed(&body_id, EmbodiedSessionChangeKind::DirectiveUpdated)
            .await;
        Ok(self.snapshot_for_body(&body_id))
    }

    /// Stops Cerebellum execution and Body actuation while retaining the Bot's write lease.
    pub(crate) async fn stop_session(
        &self,
        bot_id: &BotId,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        emergency: bool,
        reason: Option<String>,
    ) -> Result<SessionSnapshot> {
        let body_id = self.resolve_target_body(Some(bot_id), explicit_body_id, label_body_id)?;
        let reason_str = reason.unwrap_or_else(|| {
            if emergency {
                "brain emergency stop".to_owned()
            } else {
                "brain stop".to_owned()
            }
        });
        let (rev, reset_pair) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(&body_id).ok_or_else(|| {
                EmbodiedError::Conflict(format!("body '{body_id}' is not attached"))
            })?;
            if session.bound_bot_id.as_ref() != Some(bot_id) {
                return Err(EmbodiedError::Unauthorized(format!(
                    "bot '{bot_id}' does not own lease on body '{body_id}'"
                )));
            }
            let next_state = if emergency {
                SessionState::EmergencyHold
            } else {
                session.idle_or_locked_state()
            };
            let rev = session.halt_actuation(
                next_state,
                emergency,
                true,
                emergency.then(|| reason_str.clone()),
            );
            session.escalation_gate.reset_debounce();
            let reset = session
                .last_used_cerebellum_id
                .clone()
                .map(|cid| (cid, session.remote_session_id.clone()));
            (rev, reset)
        };

        self.finalize_halt(
            &body_id,
            Some(BodyControlCommand {
                mode: if emergency {
                    BodyControlMode::EmergencyHold
                } else {
                    BodyControlMode::SoftPause
                },
                directive_revision: rev,
                reason: reason_str,
            }),
            reset_pair,
        )
        .await;
        self.emit_session_changed(&body_id, EmbodiedSessionChangeKind::Stopped)
            .await;
        Ok(self.snapshot_for_body(&body_id))
    }

    /// Operator explicit safety unlock (`SafetyLocked` / `EmergencyHold` / `PausedByHuman` -> `ReadyIdle`).
    pub(crate) async fn unlock_body(
        &self,
        body_id: &str,
        reason: Option<String>,
    ) -> Result<SessionSnapshot> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let reason_str = reason.unwrap_or_else(|| "operator explicit unlock".to_owned());
        {
            let cap = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_ring_capacity;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .entry(body_id.to_owned())
                .or_insert_with(|| BodySession::new(body_id, cap, now_ms));
            session.directive_revision = session.directive_revision.saturating_add(1);
            session.safety_locked = false;
            session.hold_reason = None;
            session.human_takeover_realtime_session_id = None;
            session.human_takeover_floor_epoch = None;
            if matches!(
                session.state,
                SessionState::SafetyLocked
                    | SessionState::EmergencyHold
                    | SessionState::PausedByHuman
            ) {
                session.state = if session.bound_bot_id.is_some() {
                    SessionState::ReadyIdle
                } else {
                    SessionState::Detached
                };
            }
        }
        let snap = self.snapshot_for_body(body_id);
        if let Some(handle) = self.bodies.connection_handle(body_id) {
            handle
                .control(BodyControlCommand {
                    mode: BodyControlMode::Release,
                    directive_revision: snap.directive_revision,
                    reason: reason_str.clone(),
                })
                .await?;
        }
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
            &EmbodiedSafetyLockChangedSignal {
                body_id: body_id.to_owned(),
                locked: false,
                state: snap.state,
                reason: sanitize_untrusted_text(&reason_str, 256),
                changed_at_ms: self.now_ms(),
            },
        )
        .await;
        Ok(snap)
    }

    /// Operator explicit safety lock (`-> SafetyLocked` + `body.control(SafetyLock)`).
    pub(crate) async fn lock_body(
        &self,
        body_id: &str,
        reason: Option<String>,
    ) -> Result<SessionSnapshot> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let reason_str = reason.unwrap_or_else(|| "operator explicit lock".to_owned());
        let rev = {
            let cap = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_ring_capacity;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .entry(body_id.to_owned())
                .or_insert_with(|| BodySession::new(body_id, cap, now_ms));
            session.safety_locked = true;
            let next_state = if session.bound_bot_id.is_some() {
                SessionState::SafetyLocked
            } else {
                session.state
            };
            session.halt_actuation(next_state, true, true, Some(reason_str.clone()))
        };
        self.finalize_halt(
            body_id,
            Some(BodyControlCommand {
                mode: BodyControlMode::SafetyLock,
                directive_revision: rev,
                reason: reason_str.clone(),
            }),
            None,
        )
        .await;
        let snap = self.snapshot_for_body(body_id);
        emit_typed_signal(
            &*self.host,
            SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
            &EmbodiedSafetyLockChangedSignal {
                body_id: body_id.to_owned(),
                locked: true,
                state: snap.state,
                reason: sanitize_untrusted_text(&reason_str, 256),
                changed_at_ms: self.now_ms(),
            },
        )
        .await;
        Ok(snap)
    }

    /// Operator kill-switch (`PausedByHuman` + `body.control(EmergencyHold)` + cancel in-flight S1/S2).
    pub(crate) async fn operator_emergency_stop(
        &self,
        target_body_id: Option<&str>,
        reason: Option<String>,
    ) -> Result<Vec<String>> {
        let targets: Vec<String> = if let Some(id) = target_body_id {
            validate_identifier(id, "body")?;
            if self.bodies.get_spec(id).is_none() {
                return Err(EmbodiedError::NotFound(format!("unknown body '{id}'")));
            }
            vec![id.to_owned()]
        } else {
            self.bodies.list_specs().into_iter().map(|s| s.id).collect()
        };

        let reason_str = reason.unwrap_or_else(|| "operator emergency stop".to_owned());
        let mut stopped = Vec::new();
        for body_id in targets {
            let (rev, bound_bot) = {
                let cap = self
                    .runtime_config
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .trace_ring_capacity;
                let now_ms = self.now_ms();
                let mut sessions = self
                    .sessions
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let session = sessions
                    .entry(body_id.clone())
                    .or_insert_with(|| BodySession::new(&body_id, cap, now_ms));
                let rev = session.halt_actuation(
                    SessionState::PausedByHuman,
                    true,
                    true,
                    Some(reason_str.clone()),
                );
                if let (Some(spec), Some(hs)) = (
                    self.bodies.get_spec(&body_id),
                    self.bodies.handshake(&body_id),
                ) && self.effective_require_safety_unlock(&spec, &hs)
                {
                    session.safety_locked = true;
                }
                (rev, session.bound_bot_id.clone())
            };

            self.finalize_halt(
                &body_id,
                Some(BodyControlCommand {
                    mode: BodyControlMode::EmergencyHold,
                    directive_revision: rev,
                    reason: reason_str.clone(),
                }),
                None,
            )
            .await;
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_EMERGENCY,
                &EmbodiedSessionEmergencySignal {
                    body_id: body_id.clone(),
                    source: EmbodiedEmergencySource::Operator,
                    code: "operator_emergency_stop".to_owned(),
                    urgency: EscalationUrgency::Urgent,
                    halt_cerebellum: true,
                    reason: sanitize_untrusted_text(&reason_str, 256),
                    directive_revision: rev,
                    triggered_at_ms: self.now_ms(),
                },
            )
            .await;
            if let Some(bot_id) = bound_bot {
                let msg = format!(
                    "[Embodied Operator Emergency Stop]\nbody_id: {body_id}\nstate: paused_by_human\nreason: {reason_str}"
                );
                let _ = self
                    .host
                    .bot_talk(
                        &bot_id,
                        vec![Part::text(msg)],
                        EscalationUrgency::Urgent.to_priority(),
                        Some(format!("embodied:opstop:{body_id}:{rev}")),
                    )
                    .await;
            }
            stopped.push(body_id);
        }
        Ok(stopped)
    }

    async fn capture_body_sense(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<CapturedBodySense> {
        let perception = self
            .bodies
            .sense(body_id, include_media, stream_ids, cancel)
            .await?;

        // Update lightweight preview cache with fresh sense snapshot.
        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = sessions.get_mut(body_id) {
                s.control_revision = s.control_revision.max(perception.control_revision);
                s.last_perception_sequence = perception.sequence;
                s.last_perception_at_ms = Some(perception.timestamp_ms);
                s.last_summary_preview =
                    Some(sanitize_untrusted_text(&perception.summary_text, 240));
            }
        }

        let mut frames = Vec::new();
        let mut media_parts = Vec::new();
        let mut missing_frames = Vec::new();

        if include_media {
            for fref in &perception.frames {
                match self
                    .bodies
                    .upload_media_ref_to_blob(body_id, fref, cancel)
                    .await
                {
                    Ok((uploaded, width, height)) => {
                        frames.push(EmbodiedSenseFrame {
                            stream_id: fref.stream_id.clone(),
                            frame_id: fref.frame_id.clone(),
                            blob_id: uploaded.blob_id,
                            mime: uploaded.mime,
                            width,
                            height,
                            size_bytes: uploaded.size_bytes,
                            timestamp_ms: perception.timestamp_ms,
                        });
                        media_parts.push(uploaded.part);
                    }
                    Err(err) => {
                        missing_frames.push(fref.frame_id.clone());
                        media_parts.push(Part::text(format!(
                            "[media frame '{}' unavailable: {err}]",
                            fref.frame_id
                        )));
                    }
                }
            }
        }

        Ok(CapturedBodySense {
            perception,
            frames,
            media_parts,
            missing_frames,
        })
    }

    /// Executes an on-demand read-only `body.sense` pull for Control Plane clients and sibling
    /// extensions, returning structured telemetry plus uploaded `/v1/blobs` frame metadata.
    pub(crate) async fn sense_body(
        &self,
        body_id: &str,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<BodySenseRpcResponse> {
        validate_identifier(body_id, "body")?;
        if self.bodies.get_spec(body_id).is_none() {
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        }
        let captured = self
            .capture_body_sense(body_id, include_media, stream_ids, cancel)
            .await?;
        let p = captured.perception;
        Ok(BodySenseRpcResponse {
            body_id: body_id.to_owned(),
            sequence: p.sequence,
            timestamp_ms: p.timestamp_ms,
            summary_text: p.summary_text,
            state: p.state,
            tensors: p.tensors,
            frames: captured.frames,
            missing_frames: captured.missing_frames,
            cues: p.cues,
            active_execution: p.active_execution,
            options: p.options,
        })
    }

    /// Executes an on-demand `body.sense` pull for `bot_id` (optionally uploading captured media
    /// frames to `/v1/blobs` as `Part::Blob`).
    pub(crate) async fn observe(
        &self,
        bot_id: &BotId,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
        include_media: bool,
        stream_ids: Vec<String>,
        cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        let body_id = self.resolve_target_body(Some(bot_id), explicit_body_id, label_body_id)?;
        let captured = self
            .capture_body_sense(&body_id, include_media, stream_ids, cancel)
            .await?;
        let perception = &captured.perception;

        let mut rendered = format!(
            "seq={} observed_utc={} frames={} tensors={}",
            perception.sequence,
            format_utc_rfc3339(perception.timestamp_ms),
            perception.frames.len(),
            perception.tensors.len(),
        );
        if !perception.summary_text.trim().is_empty() {
            let _ = write!(rendered, "\n{}", perception.summary_text);
        }
        if !perception.state.is_null()
            && !perception
                .state
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
            && let Ok(compact) = serde_json::to_string(&perception.state)
        {
            let _ = write!(rendered, "\nstate: {compact}");
        }
        if let Some(ref active) = perception.active_execution
            && let Ok(compact) = serde_json::to_string(active)
        {
            let _ = write!(rendered, "\nactive_execution: {compact}");
        }
        if !perception.cues.is_empty()
            && let Ok(compact) = serde_json::to_string(&perception.cues)
        {
            let _ = write!(rendered, "\ncues: {compact}");
        }
        if !perception.options.is_empty()
            && let Ok(compact) = serde_json::to_string(&perception.options)
        {
            let _ = write!(rendered, "\noptions: {compact}");
        }
        let mut parts = vec![Part::text(wrap_untrusted_body_telemetry(
            &body_id, &rendered, 16_384,
        ))];
        parts.extend(captured.media_parts);

        Ok(CapabilityOutput::ok(parts))
    }

    /// Executes a dynamically registered Body System-2 domain tool (`ext_embodied_b_<slug>__*`),
    /// enforcing lease ownership, safety lock, S1 suspension (`BrainToolActive`), and immediate
    /// `CancelToken` preemption on `Emergency` or `PausedByHuman`.
    pub(crate) async fn invoke_body_domain_tool(
        &self,
        bot_id: &BotId,
        body_id: &str,
        tool_name: &str,
        args: Value,
        progress_tx: Option<ToolProgressSender>,
        caller_cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        let read_only = self.bodies.handshake(body_id).is_some_and(|h| {
            h.domain_tools
                .iter()
                .any(|tool| tool.name == tool_name && tool.effect.is_read_only())
        });
        let is_mutating = !read_only;
        let tool_cancel = caller_cancel.child();
        let (tool_token_id, control_revision) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(body_id).ok_or_else(|| {
                let attach_tool = encode_remote_capability_name(
                    self.host.source_id(),
                    DEFAULT_EMBODIED_GROUP,
                    TOOL_ATTACH,
                );
                EmbodiedError::Conflict(format!(
                    "body '{body_id}' is not attached; call {attach_tool} first"
                ))
            })?;
            if session.bound_bot_id.as_ref() != Some(bot_id) {
                return Err(EmbodiedError::Unauthorized(format!(
                    "bot '{bot_id}' does not own lease on body '{body_id}'"
                )));
            }
            if session.state == SessionState::SafetyLocked || session.safety_locked {
                return Err(EmbodiedError::SafetyLocked(format!(
                    "body '{body_id}' is safety-locked; ask Foreground or an operator to unlock it before calling '{tool_name}'"
                )));
            }
            if matches!(
                session.state,
                SessionState::EmergencyHold | SessionState::PausedByHuman
            ) {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{body_id}' is in state '{}' and cannot execute domain tools",
                    session.state
                )));
            }
            let token_id = session.next_tool_token_id;
            session.next_tool_token_id = session.next_tool_token_id.saturating_add(1);
            if is_mutating {
                if session.active_mutating_tools.is_empty()
                    && session.state != SessionState::BrainToolActive
                {
                    session.pre_tool_state = Some(session.state);
                }
                session.state = SessionState::BrainToolActive;
                session.active_mutating_tools.insert(token_id);
            }
            session
                .active_tool_cancels
                .insert(token_id, tool_cancel.clone());
            (token_id, session.control_revision)
        };

        let _guard = ToolLeaseGuard {
            sessions: &self.sessions,
            body_id: body_id.to_owned(),
            tool_token_id,
            is_mutating,
        };

        self.bodies
            .invoke_domain_tool(
                body_id,
                tool_name,
                control_revision,
                args,
                progress_tx,
                &tool_cancel,
            )
            .await
    }

    /// Processes an asynchronous hard `BodyEvent` (Gate 3, `Dialogue`, `HumanTakeover`, `SafetyLockChanged`).
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn on_body_event(self: &Arc<Self>, body_id: &str, event: BodyEvent) {
        match &event {
            BodyEvent::Dialogue {
                batch_id,
                lines,
                pending,
            } => {
                if let Err(err) = validate_identifier(batch_id, "dialogue batch") {
                    warn!(%body_id, %batch_id, error = %err, "dropping dialogue batch with invalid batch_id");
                    return;
                }
                if lines.is_empty() || lines.len() > MAX_DIALOGUE_LINES_PER_BATCH {
                    warn!(
                        %body_id,
                        %batch_id,
                        line_count = lines.len(),
                        "dropping dialogue batch with out-of-range line count"
                    );
                    return;
                }
                let Some(bot_id) = self
                    .sessions
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(body_id)
                    .and_then(|s| s.bound_bot_id.clone())
                else {
                    debug!(%body_id, %batch_id, "dropping dialogue batch for detached body");
                    return;
                };
                let Some(text) = format_dialogue_batch(body_id, batch_id, lines, *pending) else {
                    return;
                };
                self.enqueue_dialogue(DialogueDelivery {
                    bot_id,
                    body_id: body_id.to_owned(),
                    batch_id: batch_id.clone(),
                    text,
                });
                return;
            }
            BodyEvent::Emergency { code, summary, .. } => {
                let rev = {
                    let mut sessions = self
                        .sessions
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(session) = sessions.get_mut(body_id) {
                        let rev = session.halt_actuation(
                            SessionState::EmergencyHold,
                            true,
                            true,
                            Some(format!("{code}: {summary}")),
                        );
                        if let (Some(spec), Some(hs)) = (
                            self.bodies.get_spec(body_id),
                            self.bodies.handshake(body_id),
                        ) && self.effective_require_safety_unlock(&spec, &hs)
                        {
                            session.safety_locked = true;
                        }
                        rev
                    } else {
                        0
                    }
                };
                self.finalize_halt(
                    body_id,
                    Some(BodyControlCommand {
                        mode: BodyControlMode::EmergencyHold,
                        directive_revision: rev,
                        reason: format!("body emergency: {code}"),
                    }),
                    None,
                )
                .await;
            }
            BodyEvent::HumanTakeover { active, holder } => {
                self.apply_human_takeover(body_id, *active, holder.as_deref(), None)
                    .await;
                return;
            }
            BodyEvent::SafetyLockChanged { locked, reason } => {
                {
                    let mut sessions = self
                        .sessions
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(session) = sessions.get_mut(body_id) {
                        session.safety_locked = *locked;
                        if *locked {
                            let next_state = if session.bound_bot_id.is_some() {
                                SessionState::SafetyLocked
                            } else {
                                session.state
                            };
                            session.halt_actuation(next_state, true, true, Some(reason.clone()));
                        } else if session.state == SessionState::SafetyLocked {
                            session.state = SessionState::ReadyIdle;
                            session.hold_reason = None;
                        }
                    }
                }
                let snap = self.snapshot_for_body(body_id);
                emit_typed_signal(
                    &*self.host,
                    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
                    &EmbodiedSafetyLockChangedSignal {
                        body_id: body_id.to_owned(),
                        locked: *locked,
                        state: snap.state,
                        reason: sanitize_untrusted_text(reason, 256),
                        changed_at_ms: self.now_ms(),
                    },
                )
                .await;
                return;
            }
            BodyEvent::Alert { .. } | BodyEvent::ExecutionStuck { .. } => {}
        }

        // Gate 3 dispatch via EscalationGate.
        let decision = {
            let cooldown_secs = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .escalation_cooldown_secs;
            let now_ms = self.now_ms();
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut(body_id).and_then(|s| {
                s.escalation_gate
                    .evaluate_body_event(&event, cooldown_secs, now_ms)
            })
        };
        if let Some(esc) = decision {
            if esc.halt_cerebellum
                && esc.urgency != EscalationUrgency::Urgent
                && let Some(handle) = self.bodies.connection_handle(body_id)
            {
                let (rev, _) = self.current_revision_and_state(body_id);
                let _ = handle
                    .control(BodyControlCommand {
                        mode: BodyControlMode::SoftPause,
                        directive_revision: rev,
                        reason: format!("body alert halt: {}", esc.code),
                    })
                    .await;
            }
            let emergency_source = if matches!(event, BodyEvent::Emergency { .. }) {
                EmbodiedEmergencySource::Body
            } else {
                EmbodiedEmergencySource::Escalation
            };
            self.dispatch_escalation(body_id, esc, emergency_source)
                .await;
        }
    }

    async fn apply_human_takeover(
        &self,
        body_id: &str,
        active: bool,
        holder: Option<&str>,
        realtime_origin: Option<(&str, Option<u64>)>,
    ) {
        let req_unlock = self
            .bodies
            .get_spec(body_id)
            .zip(self.bodies.handshake(body_id))
            .is_some_and(|(s, h)| self.effective_require_safety_unlock(&s, &h));

        let Some((transitioned, stop_cmd, bound_bot, new_state)) = ({
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut(body_id).and_then(|session| {
                if active {
                    apply_human_takeover_activate(session, holder, realtime_origin)
                } else {
                    apply_human_takeover_release(session, req_unlock, realtime_origin)
                }
            })
        }) else {
            return;
        };

        if let Some(cmd) = stop_cmd {
            self.finalize_halt(body_id, Some(cmd), None).await;
        }
        if transitioned {
            let change = if active {
                EmbodiedSessionChangeKind::HumanTakeover
            } else {
                EmbodiedSessionChangeKind::HumanReleased
            };
            self.emit_session_changed(body_id, change).await;
            if let Some(bot_id) = bound_bot {
                let msg = format!(
                    "[Embodied Human Takeover]\nbody_id: {body_id}\nactive: {active}\nstate: {new_state}"
                );
                let _ = self
                    .host
                    .bot_talk(
                        &bot_id,
                        vec![Part::text(msg)],
                        if active {
                            EscalationUrgency::Urgent.to_priority()
                        } else {
                            EscalationUrgency::Normal.to_priority()
                        },
                        None,
                    )
                    .await;
            }
        }
    }

    /// Consumes sibling `om-ext-realtime` Floor Control and room lifecycle signals
    /// (`realtime.floor.changed` and `realtime.session.closed`) to yield or return control cleanly
    /// (`PausedByHuman`).
    pub(crate) async fn on_realtime_floor_signal(&self, name: &str, payload: &Value) {
        let Some(rt_session_id) = payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };

        let (active, holder, floor_epoch) = match name {
            "realtime.floor.changed" => {
                let Some(floor) = payload.get("floor") else {
                    return;
                };
                let Some(state) = floor.get("state").and_then(Value::as_str) else {
                    return;
                };
                let epoch = floor.get("lease_epoch").and_then(Value::as_u64);
                match state {
                    "human_owned" => {
                        let holder = floor
                            .get("holder_participant_identity")
                            .or_else(|| floor.get("holder_source_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        (true, holder, epoch)
                    }
                    "agent_owned" | "released" => (false, None, epoch),
                    _ => return,
                }
            }
            "realtime.session.closed" => (false, None, None),
            _ => return,
        };

        let body_ids = self.resolve_realtime_target_bodies(payload);
        for body_id in body_ids {
            self.apply_human_takeover(
                &body_id,
                active,
                holder.as_deref(),
                Some((rt_session_id, floor_epoch)),
            )
            .await;
        }
    }

    fn resolve_realtime_target_bodies(&self, payload: &Value) -> Vec<String> {
        let kind = payload.get("kind").and_then(Value::as_str);
        if kind != Some("robot") {
            return Vec::new();
        }

        if let Some(id) = payload
            .get("metadata")
            .and_then(|meta| meta.get("body_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return vec![id.to_owned()];
        }

        if let Some(rk) = payload
            .get("resource_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(id) = rk
                .strip_prefix("body:")
                .or_else(|| rk.strip_prefix("robot:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return vec![id.to_owned()];
            }
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sessions.contains_key(rk) {
                return vec![rk.to_owned()];
            }
        }

        Vec::new()
    }

    /// Deterministically stops and detaches every Body leased to a `Closed` specialist Bot.
    pub(crate) async fn on_bot_closed(&self, bot_id: &BotId) {
        let body_ids = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            bodies_bound_to_bot(&sessions, bot_id)
        };

        for body_id in body_ids {
            let _ = self
                .detach_inner(
                    None,
                    Some(&body_id),
                    None,
                    &format!("bound bot '{bot_id}' closed"),
                    false,
                )
                .await;
        }
    }

    /// Deterministically halts and detaches all active sessions on `Signal::TokenRevoked`.
    pub(crate) async fn on_auth_token_revoked(&self, label: &str) {
        let active_bodies: Vec<String> = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(id, s)| s.bound_bot_id.is_some().then_some(id.clone()))
            .collect();
        for body_id in active_bodies {
            let _ = self
                .detach(
                    None,
                    Some(&body_id),
                    None,
                    &format!("auth token revoked ({label})"),
                )
                .await;
        }
    }

    /// Renders `< 1 ms` KV-cache-safe `Zone 3A` `BeforeInfer` telemetry injection:
    /// - Returns empty `Vec` for `Actor::Foreground` and unbound Bots.
    /// - Bounds total output to `<= 2 KiB` wrapped strictly in `<untrusted_body_telemetry body="...">`.
    #[must_use]
    pub(crate) fn render_before_infer(&self, actor: Option<&Actor>) -> Vec<String> {
        let Some(Actor::Bot { id: bot_id, .. }) = actor else {
            return Vec::new();
        };

        let sessions = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let body_ids = bodies_bound_to_bot(&sessions, bot_id);
        if body_ids.is_empty() {
            return Vec::new();
        }

        let per_body_budget = (MAX_BEFORE_INFER_BYTES / body_ids.len()).max(256);
        let mut out = Vec::with_capacity(body_ids.len());
        for body_id in body_ids {
            let Some(session) = sessions.get(&body_id) else {
                continue;
            };
            let online = self.bodies.is_online(&body_id);
            let mut body_text = String::new();
            let _ = writeln!(
                body_text,
                "online={} state={} safety_locked={}",
                online, session.state, session.safety_locked
            );
            if let Some(ref dir) = session.directive {
                let _ = writeln!(
                    body_text,
                    "directive_intent={}",
                    sanitize_untrusted_text(&dir.intent, 180)
                );
            }
            if let Some(ref hold) = session.hold_reason {
                let _ = writeln!(
                    body_text,
                    "hold_reason={}",
                    sanitize_untrusted_text(hold, 180)
                );
            }
            if let Some(ref summary) = session.last_summary_preview {
                let _ = writeln!(
                    body_text,
                    "perception_seq={} summary={}",
                    session.last_perception_sequence,
                    sanitize_untrusted_text(summary, MAX_UNTRUSTED_TEXT_BYTES.min(360))
                );
            }
            out.push(wrap_untrusted_body_telemetry(
                &body_id,
                body_text.trim_end(),
                per_body_budget,
            ));
        }

        out
    }

    /// Returns snapshots for all registered or tracked Bodies matching optional `filter`.
    #[must_use]
    pub(crate) fn list_snapshots(&self, filter: &SessionListRequest) -> Vec<SessionSnapshot> {
        let mut ids = BTreeSet::new();
        for spec in self.bodies.list_specs() {
            ids.insert(spec.id);
        }
        for id in self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
        {
            ids.insert(id.clone());
        }
        ids.into_iter()
            .map(|id| self.snapshot_for_body(&id))
            .filter(|snap| {
                filter.online.is_none_or(|o| snap.online == o)
                    && filter.state.is_none_or(|st| snap.state == st)
                    && filter
                        .bot_id
                        .as_ref()
                        .is_none_or(|b| snap.bound_bot_id.as_ref() == Some(b))
            })
            .collect()
    }

    /// Returns one [`SessionSnapshot`] for `body_id`.
    #[must_use]
    pub(crate) fn snapshot_for_body(&self, body_id: &str) -> SessionSnapshot {
        let spec = self.bodies.get_spec(body_id);
        let hs = self.bodies.handshake(body_id);
        let online = self.bodies.is_online(body_id);
        let (raw_group, _) = self.bodies.mounted_group_info(body_id);
        let ns_group = raw_group
            .as_deref()
            .map(|g| namespace_remote_group(self.host.source_id(), g));

        let display_name = hs
            .as_ref()
            .map(|h| h.display_name.clone())
            .or_else(|| spec.as_ref().and_then(|s| s.display_name.clone()))
            .unwrap_or_else(|| body_id.to_owned());
        let kind_label = hs.as_ref().and_then(|h| h.kind_label.clone());
        let require_safety_unlock = match (spec.as_ref(), hs.as_ref()) {
            (Some(s), Some(h)) => self.effective_require_safety_unlock(s, h),
            (Some(s), None) => {
                s.force_require_safety_unlock
                    || self
                        .runtime_config
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .force_require_safety_unlock
            }
            _ => false,
        };

        let sessions = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get(body_id) {
            let explicit_none = session
                .directive
                .as_ref()
                .and_then(|d| d.cerebellum_override.as_deref())
                .or(session.session_cerebellum_override.as_deref())
                .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("none"));
            let active_cerebellum_id = if explicit_none {
                None
            } else {
                session.last_used_cerebellum_id.clone().or_else(|| {
                    spec.as_ref()
                        .filter(|s| !s.cerebellum_disabled)
                        .and_then(|s| s.default_cerebellum_id.clone())
                })
            };
            SessionSnapshot {
                body_id: body_id.to_owned(),
                display_name,
                kind_label,
                online,
                state: session.state,
                bound_bot_id: session.bound_bot_id.clone(),
                require_safety_unlock,
                safety_locked: session.safety_locked,
                active_cerebellum_id,
                directive_revision: session.directive_revision,
                directive: session.directive.clone(),
                dynamic_group_name: raw_group,
                namespaced_group_name: ns_group,
                last_perception_sequence: session.last_perception_sequence,
                last_perception_at_ms: session.last_perception_at_ms,
                last_summary_preview: session.last_summary_preview.clone(),
                total_steps: session.total_steps,
                stale_dropped_steps: session.stale_dropped_steps,
                total_escalations: session.total_escalations,
                hold_reason: session.hold_reason.clone(),
            }
        } else {
            let active_cerebellum_id = spec
                .as_ref()
                .filter(|s| !s.cerebellum_disabled)
                .and_then(|s| s.default_cerebellum_id.clone());
            SessionSnapshot {
                body_id: body_id.to_owned(),
                display_name,
                kind_label,
                online,
                state: SessionState::Detached,
                bound_bot_id: None,
                require_safety_unlock,
                safety_locked: require_safety_unlock,
                active_cerebellum_id,
                directive_revision: 0,
                directive: None,
                dynamic_group_name: raw_group,
                namespaced_group_name: ns_group,
                last_perception_sequence: 0,
                last_perception_at_ms: None,
                last_summary_preview: None,
                total_steps: 0,
                stale_dropped_steps: 0,
                total_escalations: 0,
                hold_reason: None,
            }
        }
    }

    /// Exports up to `limit` black-box trace ticks from `SessionRecorder`, optionally after
    /// `after_step_sequence` for cursor-based live tailing.
    pub(crate) fn session_trace(
        &self,
        body_id: &str,
        limit: usize,
        after_step_sequence: Option<u64>,
    ) -> Result<SessionTraceResponse> {
        validate_identifier(body_id, "body")?;
        let sessions = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = sessions.get(body_id) else {
            if self.bodies.get_spec(body_id).is_some() {
                return Ok(SessionTraceResponse {
                    body_id: body_id.to_owned(),
                    entries: Vec::new(),
                    latest_step_sequence: 0,
                    has_more: false,
                });
            }
            return Err(EmbodiedError::NotFound(format!("unknown body '{body_id}'")));
        };
        let (entries, latest_step_sequence, has_more) = session
            .recorder
            .query(limit.clamp(1, 4_096), after_step_sequence);
        Ok(SessionTraceResponse {
            body_id: body_id.to_owned(),
            entries,
            latest_step_sequence,
            has_more,
        })
    }

    /// Stops all per-Body control loops and dialogue workers cleanly on daemon shutdown.
    pub(crate) async fn shutdown_all(&self) {
        let tasks: Vec<LoopTaskHandle> = {
            let mut guard = self.loop_tasks.lock().await;
            std::mem::take(&mut *guard).into_values().collect()
        };
        for t in tasks {
            t.cancel.cancel();
            let _ = t.join.await;
        }
        let dialogue_handles: Vec<DialogueWorkerHandle> = {
            let mut guard = self
                .dialogue_workers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard).into_values().collect()
        };
        for h in dialogue_handles {
            h.cancel.cancel();
            drop(h.tx);
            let _ = h.join.await;
        }
    }

    fn enqueue_dialogue(self: &Arc<Self>, delivery: DialogueDelivery) {
        let tx = {
            let mut workers = self
                .dialogue_workers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = workers.get(&delivery.body_id)
                && !existing.tx.is_closed()
            {
                existing.tx.clone()
            } else {
                let (tx, rx) = mpsc::channel(DIALOGUE_QUEUE_CAPACITY);
                let cancel = CancelToken::new();
                let join = spawn_dialogue_worker(Arc::clone(self), rx, cancel.clone());
                workers.insert(
                    delivery.body_id.clone(),
                    DialogueWorkerHandle {
                        tx: tx.clone(),
                        cancel,
                        join,
                    },
                );
                tx
            }
        };
        if let Err(err) = tx.try_send(delivery) {
            let dropped = err.into_inner();
            warn!(
                body_id = %dropped.body_id,
                batch_id = %dropped.batch_id,
                "dropping dialogue batch because per-body delivery queue is full or closed"
            );
        }
    }

    async fn stop_dialogue_worker(&self, body_id: &str) {
        let handle = {
            let mut workers = self
                .dialogue_workers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            workers.remove(body_id)
        };
        if let Some(h) = handle {
            h.cancel.cancel();
            drop(h.tx);
            let _ = h.join.await;
        }
    }

    // -----------------------------------------------------------------------
    // Internal Helpers Used by `control_loop.rs`
    // -----------------------------------------------------------------------

    pub(crate) fn effective_max_rate_hz(&self, body_id: &str) -> u32 {
        let cfg_cap = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .default_max_rate_hz;
        let spec_override = self
            .bodies
            .get_spec(body_id)
            .and_then(|s| s.max_rate_hz_override);
        let hs_rate = self.bodies.handshake(body_id).map(|h| h.max_rate_hz);
        spec_override
            .or(hs_rate)
            .unwrap_or(cfg_cap)
            .clamp(1, cfg_cap.max(1))
    }

    pub(crate) async fn prepare_control_tick(
        &self,
        body_id: &str,
        frame: &BodyPerceptionFrame,
    ) -> Option<ControlTickContext> {
        let body_spec = self.bodies.get_spec(body_id)?;
        let handshake = self.bodies.handshake(body_id)?;
        let handle = self.bodies.connection_handle(body_id)?;
        let runtime_cfg = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let now_ms = self.now_ms();
        let (directive, session_override, remote_session_id, step_cancel, rtc_frozen_prefix) = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get(body_id)?;
            if session.state != SessionState::CerebellumActive || session.safety_locked {
                return None;
            }
            (
                session.directive.clone()?,
                session.session_cerebellum_override.clone(),
                session.remote_session_id.clone(),
                session.active_step_cancel.clone(),
                session.compute_rtc_frozen_prefix(now_ms),
            )
        };

        // Check Directive TTL expiration before skipping empty options or invoking remote Cerebellum.
        if let Some(exp) = directive.expires_at_ms
            && now_ms >= exp
        {
            self.handle_directive_expired(body_id, directive.directive_revision)
                .await;
            return None;
        }

        if handshake.supports_projection_context {
            frame
                .projection
                .as_ref()
                .filter(|p| p.directive_revision == directive.directive_revision)?;
        }
        if frame.options.is_empty()
            && handshake.supported_action_modes == [ActionMode::DiscreteChoice]
        {
            return None;
        }

        let resolved = match self.cerebellums.resolve_for_session(
            &body_spec,
            &handshake,
            session_override.as_deref(),
            Some(&directive),
        ) {
            Ok(Some(r)) => r,
            Ok(None) => return None,
            Err(err) => {
                warn!(body_id = %body_id, error = %err, "no healthy cerebellum available; pausing and escalating");
                self.halt_and_escalate_unavailable(body_id, &err.to_string())
                    .await;
                return None;
            }
        };

        // Hybrid Bodies may still resolve to `DiscreteChoice` with empty `options[]`.
        if resolved.action_mode == ActionMode::DiscreteChoice && frame.options.is_empty() {
            return None;
        }

        // Commit step counters and active cerebellum ID atomically — bail out if the session
        // paused, locked, or switched directive_revision while resolving.
        let step_sequence = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let s = sessions.get_mut(body_id)?;
            if s.state != SessionState::CerebellumActive
                || s.safety_locked
                || s.directive_revision != directive.directive_revision
            {
                return None;
            }
            s.step_sequence = s.step_sequence.saturating_add(1);
            s.total_steps = s.total_steps.saturating_add(1);
            s.last_used_cerebellum_id = Some(resolved.spec.id.clone());
            s.step_sequence
        };

        let hysteresis = HysteresisPolicy::resolve(
            runtime_cfg.default_switch_margin,
            runtime_cfg.default_min_commit_ms,
            handshake.hysteresis_hint,
            body_spec.hysteresis_override,
        );

        Some(ControlTickContext {
            directive,
            handshake,
            resolved,
            handle,
            hysteresis,
            runtime_cfg,
            step_sequence,
            remote_session_id,
            step_cancel,
            rtc_frozen_prefix,
        })
    }

    pub(crate) fn record_action_chunk_dispatch(
        &self,
        body_id: &str,
        dt_ms: u32,
        steps: Vec<Vec<f32>>,
        last_latency_ms: u64,
    ) {
        let now_ms = self.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(body_id) {
            session.last_action_chunk = Some(LastDispatchedChunk {
                dispatched_at_ms: now_ms,
                dt_ms,
                steps,
                last_latency_ms,
            });
        }
    }

    pub(crate) fn resolve_cerebellum_frames(
        &self,
        body_id: &str,
        refs: &[crate::contract::MediaFrameRef],
    ) -> Vec<CerebellumMediaFrame> {
        self.bodies.resolve_cerebellum_frames(body_id, refs)
    }

    pub(crate) async fn execute_cerebellum_step(
        &self,
        resolved: &ResolvedCerebellum,
        handshake: &BodyHandshake,
        req: &CerebellumStepRequest,
        default_timeout_ms: u64,
        circuit_breaker_threshold: u32,
        cancel: &CancelToken,
    ) -> Result<CerebellumStepResponse> {
        self.cerebellums
            .execute_step(
                resolved,
                handshake,
                req,
                default_timeout_ms,
                circuit_breaker_threshold,
                cancel,
            )
            .await
    }

    pub(crate) fn current_revision_and_state(&self, body_id: &str) -> (u64, SessionState) {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map_or((0, SessionState::Detached), |s| {
                (s.directive_revision, s.state)
            })
    }

    pub(crate) fn is_cerebellum_active(&self, body_id: &str) -> bool {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .is_some_and(|s| s.state == SessionState::CerebellumActive && !s.safety_locked)
    }

    pub(crate) fn next_execute_sequence(&self, body_id: &str) -> u64 {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.get_mut(body_id).map_or(1, |s| {
            s.execute_sequence = s.execute_sequence.saturating_add(1);
            s.execute_sequence
        })
    }

    pub(crate) fn record_trace(&self, body_id: &str, entry: SessionTraceEntry) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = sessions.get_mut(body_id) {
            s.recorder.record(entry);
        }
    }

    pub(crate) fn record_stale_drop(&self, body_id: &str, entry: SessionTraceEntry) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = sessions.get_mut(body_id) {
            s.stale_dropped_steps = s.stale_dropped_steps.saturating_add(1);
            s.recorder.record(entry);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn record_failed_step(
        &self,
        body_id: &str,
        directive_revision: u64,
        step_sequence: u64,
        perception_sequence: u64,
        cerebellum_id: &str,
        option_count: usize,
        error: &str,
    ) {
        self.record_trace(
            body_id,
            SessionTraceEntry {
                usage: None,
                axis_choices: std::collections::BTreeMap::new(),
                frame_age_ms: None,
                timestamp_ms: self.now_ms(),
                body_id: body_id.to_owned(),
                directive_revision,
                step_sequence,
                perception_sequence,
                cerebellum_id: cerebellum_id.to_owned(),
                latency_ms: 0,
                option_count,
                selected_option_id: None,
                top1_probability: None,
                normalized_entropy: None,
                disposition: HysteresisDecisionKind::StepFailed,
                execute_status: None,
                execute_sequence: None,
                escalation_code: None,
                note: Some(format!("step failed: {error}")),
            },
        );
        // Check if the cerebellum circuit is now open and no fallback remains.
        if let Ok(summary) = self.cerebellums.get(cerebellum_id)
            && summary.circuit_open
            && summary.spec.fallback_id.is_none()
        {
            self.halt_and_escalate_unavailable(body_id, error).await;
        }
    }

    pub(crate) fn evaluate_step_escalation(
        &self,
        body_id: &str,
        escalation: &CerebellumEscalation,
        confidence: &CerebellumConfidence,
        active_execution: Option<&crate::contract::ActiveExecution>,
        stop_probability: Option<f32>,
    ) -> Option<EscalationDecision> {
        let cfg = {
            let rt = self
                .runtime_config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            EscalationGateConfig {
                confirm_ticks: rt.escalation_confirm_ticks,
                cooldown_secs: rt.escalation_cooldown_secs,
                min_confidence: rt.escalation_min_confidence,
                max_entropy: rt.escalation_max_entropy,
            }
        };
        let now_ms = self.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.get_mut(body_id).and_then(|s| {
            s.escalation_gate.evaluate_cerebellum_step(
                escalation,
                confidence,
                active_execution,
                stop_probability,
                cfg,
                now_ms,
            )
        })
    }

    pub(crate) async fn handle_directive_expired(&self, body_id: &str, revision: u64) {
        let default = self
            .bodies
            .handshake(body_id)
            .and_then(|h| h.default_activity);
        let new_rev = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = sessions.get_mut(body_id)
                && s.directive_revision == revision
            {
                let next_state = s.idle_or_locked_state();
                let revision = s.halt_actuation(next_state, false, true, None);
                if let Some(intent) = default.as_deref() {
                    s.start_default_activity(intent, self.now_ms());
                }
                Some(revision)
            } else {
                None
            }
        };
        let Some(rev) = new_rev else {
            return;
        };
        self.finalize_halt(
            body_id,
            Some(BodyControlCommand {
                mode: BodyControlMode::SoftPause,
                directive_revision: rev,
                reason: "directive ttl expired".to_owned(),
            }),
            None,
        )
        .await;
        self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Stopped)
            .await;
        if default.is_some() {
            if let Err(err) = self.publish_projection_context(body_id).await {
                warn!(body_id, error = %err, "failed to publish default activity");
            }
            return;
        }
        self.dispatch_escalation(
            body_id,
            EscalationDecision {
                code: "directive_expired".to_owned(),
                urgency: EscalationUrgency::Normal,
                halt_cerebellum: true,
                reason: "active directive TTL expired".to_owned(),
                frame_id: None,
            },
            EmbodiedEmergencySource::Escalation,
        )
        .await;
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn dispatch_escalation(
        &self,
        body_id: &str,
        decision: EscalationDecision,
        emergency_source: EmbodiedEmergencySource,
    ) {
        let (bound_bot, rev, summary_preview) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(s) = sessions.get_mut(body_id) else {
                return;
            };
            s.total_escalations = s.total_escalations.saturating_add(1);
            if decision.halt_cerebellum {
                if decision.urgency == EscalationUrgency::Urgent {
                    s.halt_actuation(
                        SessionState::EmergencyHold,
                        true,
                        true,
                        Some(format!("{}: {}", decision.code, decision.reason)),
                    );
                } else if s.state == SessionState::CerebellumActive {
                    let next_state = s.idle_or_locked_state();
                    s.halt_actuation(next_state, false, true, None);
                } else {
                    s.cancel_in_flight_step();
                }
            }
            (
                s.bound_bot_id.clone(),
                s.directive_revision,
                s.last_summary_preview.clone(),
            )
        };

        let sanitized_reason = sanitize_untrusted_text(&decision.reason, 256);
        if decision.urgency == EscalationUrgency::Urgent {
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_EMERGENCY,
                &EmbodiedSessionEmergencySignal {
                    body_id: body_id.to_owned(),
                    source: emergency_source,
                    code: decision.code.clone(),
                    urgency: decision.urgency,
                    halt_cerebellum: decision.halt_cerebellum,
                    reason: sanitized_reason,
                    directive_revision: rev,
                    triggered_at_ms: self.now_ms(),
                },
            )
            .await;
        } else {
            emit_typed_signal(
                &*self.host,
                SIGNAL_SUFFIX_SESSION_ESCALATED,
                &EmbodiedSessionEscalatedSignal {
                    body_id: body_id.to_owned(),
                    bound_bot_id: bound_bot.clone(),
                    code: decision.code.clone(),
                    urgency: decision.urgency,
                    halt_cerebellum: decision.halt_cerebellum,
                    reason: sanitized_reason,
                    directive_revision: rev,
                    escalated_at_ms: self.now_ms(),
                },
            )
            .await;
        }

        let Some(bot_id) = bound_bot else {
            return;
        };

        let mut text = format!(
            "[Body update]\nbody_id: {body_id}\ncode: {}\nurgency: {}\nmotion_paused: {}\n",
            decision.code, decision.urgency, decision.halt_cerebellum
        );
        let untrusted_detail = match summary_preview {
            Some(prev) => format!("reason: {}\nlatest_summary: {prev}", decision.reason),
            None => format!("reason: {}", decision.reason),
        };
        text.push_str(&wrap_untrusted_body_telemetry(
            body_id,
            &untrusted_detail,
            1_024,
        ));

        let mut parts = vec![Part::text(text)];
        if let Some(ref frame_id) = decision.frame_id {
            let cancel = CancelToken::new();
            if let Some(blob_part) = self
                .bodies
                .upload_frame_id_if_cached(body_id, frame_id, &cancel)
                .await
            {
                parts.push(blob_part);
            }
        }

        let idem_key = format!(
            "embodied:esc:{body_id}:{}:{rev}:{}",
            decision.code,
            self.now_ms() / 1_000
        );
        if let Err(err) = self
            .host
            .bot_talk(
                &bot_id,
                parts,
                decision.urgency.to_priority(),
                Some(idem_key),
            )
            .await
        {
            warn!(body_id = %body_id, bot_id = %bot_id, error = %err, "bot.talk escalation dispatch failed");
        }
    }

    async fn halt_and_escalate_unavailable(&self, body_id: &str, err_detail: &str) {
        let rev = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(s) = sessions.get_mut(body_id) {
                let next_state = s.idle_or_locked_state();
                s.halt_actuation(next_state, false, true, None)
            } else {
                0
            }
        };
        self.finalize_halt(
            body_id,
            Some(BodyControlCommand {
                mode: BodyControlMode::SoftPause,
                directive_revision: rev,
                reason: "cerebellum unavailable".to_owned(),
            }),
            None,
        )
        .await;
        self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Stopped)
            .await;
        self.dispatch_escalation(
            body_id,
            EscalationDecision {
                code: "cerebellum_unavailable".to_owned(),
                urgency: EscalationUrgency::High,
                halt_cerebellum: true,
                reason: format!("remote cerebellum failed or circuit open: {err_detail}"),
                frame_id: None,
            },
            EmbodiedEmergencySource::Escalation,
        )
        .await;
    }

    async fn emit_session_changed(&self, body_id: &str, change: EmbodiedSessionChangeKind) {
        let snap = self.snapshot_for_body(body_id);
        let event = EmbodiedSessionChangedSignal {
            body_id: snap.body_id,
            change,
            state: snap.state,
            bound_bot_id: snap.bound_bot_id,
            safety_locked: snap.safety_locked,
            directive_revision: snap.directive_revision,
            directive_intent: snap
                .directive
                .as_ref()
                .map(|d| sanitize_untrusted_text(&d.intent, 180)),
            active_cerebellum_id: snap.active_cerebellum_id,
            hold_reason: snap
                .hold_reason
                .as_deref()
                .map(|r| sanitize_untrusted_text(r, 180)),
            changed_at_ms: self.now_ms(),
        };
        emit_typed_signal(&*self.host, SIGNAL_SUFFIX_SESSION_CHANGED, &event).await;
    }

    async fn finalize_halt(
        &self,
        body_id: &str,
        stop_cmd: Option<BodyControlCommand>,
        reset_pair: Option<(String, String)>,
    ) {
        if let Some(cmd) = stop_cmd
            && let Some(handle) = self.bodies.connection_handle(body_id)
        {
            let _ = handle.control(cmd).await;
        }
        self.clear_saved_work(body_id).await;
        if let Some((cid, sid)) = reset_pair {
            self.cerebellums.reset_session(&cid, &sid).await;
        }
    }

    /// Best-effort projects `ext:embodied:body` on `bot_id` to its first active leased Body (or
    /// clears it when no Bodies remain bound). Skips RPC when `known_label` already matches.
    async fn sync_bot_body_label(&self, bot_id: &BotId, known_label: KnownLabel<'_>) {
        let desired = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            bodies_bound_to_bot(&sessions, bot_id).into_iter().next()
        };
        if matches!(known_label, KnownLabel::Observed(current) if current == desired.as_deref()) {
            return;
        }
        if let Err(err) = self
            .host
            .patch_bot_body_label(bot_id, desired.as_deref())
            .await
        {
            debug!(
                bot_id = %bot_id,
                desired_body = ?desired,
                error = %err,
                "best-effort ext:embodied:body label sync skipped"
            );
        }
    }

    fn effective_require_safety_unlock(
        &self,
        body_spec: &BodySpec,
        handshake: &BodyHandshake,
    ) -> bool {
        let global_force = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .force_require_safety_unlock;
        handshake.require_safety_unlock || body_spec.force_require_safety_unlock || global_force
    }

    fn resolve_target_body(
        &self,
        bot_id: Option<&BotId>,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
    ) -> Result<String> {
        if let Some(raw) = explicit_body_id.map(str::trim).filter(|s| !s.is_empty()) {
            validate_identifier(raw, "body")?;
            return Ok(raw.to_owned());
        }
        let Some(bot) = bot_id else {
            return Err(EmbodiedError::InvalidArgument(
                "body_id is required".to_owned(),
            ));
        };
        let bound = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            bodies_bound_to_bot(&sessions, bot)
        };
        match bound.as_slice() {
            [only] => Ok(only.clone()),
            [] => {
                if let Some(raw) = label_body_id.map(str::trim).filter(|s| !s.is_empty()) {
                    validate_identifier(raw, "body")?;
                    return Ok(raw.to_owned());
                }
                let attach_tool = encode_remote_capability_name(
                    self.host.source_id(),
                    DEFAULT_EMBODIED_GROUP,
                    TOOL_ATTACH,
                );
                Err(EmbodiedError::Conflict(format!(
                    "bot '{bot}' is not attached to any Body; call {attach_tool} first"
                )))
            }
            many => Err(EmbodiedError::InvalidArgument(format!(
                "bot '{bot}' is attached to {} Bodies ({}); specify body_id explicitly",
                many.len(),
                many.join(", ")
            ))),
        }
    }
}

fn format_dialogue_batch(
    body_id: &str,
    batch_id: &str,
    lines: &[crate::contract::Utterance],
    pending: bool,
) -> Option<String> {
    let mut message = String::from(
        "Public conversation in order. Each entry records the UTC time and scene when spoken.",
    );
    if pending {
        message.push_str(" More lines are coming; wait for them before changing anything.");
    }
    for line in lines {
        let Ok(raw) = serde_json::to_string(line) else {
            warn!(%body_id, %batch_id, "dropping dialogue batch with unserializable utterance");
            return None;
        };
        if raw.len() > MAX_DIALOGUE_LINE_BYTES {
            warn!(
                %body_id,
                %batch_id,
                bytes = raw.len(),
                "dropping dialogue batch exceeding per-utterance byte limit"
            );
            return None;
        }
        let utc = format_utc_rfc3339(i64::try_from(line.received_at_ms).unwrap_or(0));
        let speaker = sanitize_untrusted_text(&line.speaker, 128);
        let utterance_text = sanitize_untrusted_text(&line.text, 2_048);
        let _ = write!(
            message,
            "\n[{utc} #{}] {speaker}: {utterance_text}",
            line.sequence
        );
        let has_scene = !line.scene.is_null()
            && line
                .scene
                .as_object()
                .is_none_or(|entries| !entries.is_empty());
        if has_scene && let Ok(scene_json) = serde_json::to_string(&line.scene) {
            let _ = write!(message, "\n  scene: {scene_json}");
        }
    }
    Some(wrap_untrusted_body_telemetry(body_id, &message, 65_536))
}

fn spawn_dialogue_worker(
    coordinator: Arc<SessionCoordinator>,
    mut rx: mpsc::Receiver<DialogueDelivery>,
    cancel: CancelToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(Some(delivery)) = cancel.run_until_cancelled(rx.recv()).await {
            let key = format!(
                "embodied:dialogue:{}:{}",
                delivery.body_id, delivery.batch_id
            );
            let mut delivered = false;
            for attempt in 0..3_u64 {
                let still_bound = coordinator
                    .sessions
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&delivery.body_id)
                    .and_then(|s| s.bound_bot_id.as_ref())
                    == Some(&delivery.bot_id);
                if !still_bound {
                    delivered = true;
                    break;
                }
                if coordinator
                    .host
                    .bot_talk(
                        &delivery.bot_id,
                        vec![Part::text(delivery.text.clone())],
                        proto::event::Priority::High,
                        Some(key.clone()),
                    )
                    .await
                    .is_ok()
                {
                    delivered = true;
                    break;
                }
                let backoff = std::time::Duration::from_millis(100 * (attempt + 1));
                if cancel
                    .run_until_cancelled(tokio::time::sleep(backoff))
                    .await
                    .is_none()
                {
                    return;
                }
            }
            if !delivered {
                warn!(
                    body_id = %delivery.body_id,
                    batch_id = %delivery.batch_id,
                    "dialogue delivery incomplete after retries"
                );
            }
        }
    })
}
