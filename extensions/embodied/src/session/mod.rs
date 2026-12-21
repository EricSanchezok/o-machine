// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-neutral dual-brain [`SessionCoordinator`]:
//! - Exclusive `1 Body -> max 1 Bot` write lease (`1 Bot -> N Bodies`).
//! - Separated operator vs Body safety locks (`SafetyLocked <-> ReadyIdle`) and emergency hold.
//! - Monotonic `directive_revision`, single-in-flight control loop orchestration, and S1/S2
//!   arbitration with immediate `CancelToken` preemption on `Emergency` or `PausedByHuman`.
//! - Modularized across `state`, `steady_state`, `reconnect`, `takeover`, `dialogue`, `observe`,
//!   `escalation_dispatch`, `control_loop`, `escalation`, `hysteresis`, and `recorder`.

pub(crate) mod activity;
pub(crate) mod control_loop;
mod dialogue;
pub(crate) mod escalation;
mod escalation_dispatch;
pub(crate) mod hysteresis;
mod observe;
mod reconnect;
pub(crate) mod recorder;
mod state;
pub(crate) mod steady_state;
mod takeover;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proto::capability::{InvocationChannel, encode_remote_capability_name, namespace_remote_group};
use proto::event::{Part, StreamFrame};
use proto::{BotId, CapabilityOutput, Value};
use sdk::CancelToken;
use tokio::sync::{Mutex, oneshot};
use tracing::{debug, info, warn};

use crate::body::{BodyRegistry, ToolProgressSender};
use crate::cerebellum::{CerebellumRegistry, ResolvedCerebellum, StepExecutionError};
use crate::config::EmbodiedRuntimeConfig;
use crate::contract::{
    ActionMode, BodyControlCommand, BodyControlMode, BodyEvent, BodyExecuteAck, BodyHandshake,
    BodyPerceptionFrame, BodySpec, CerebellumConfidence, CerebellumEscalation,
    CerebellumMediaFrame, CerebellumStepRequest, CerebellumStepResponse, DEFAULT_EMBODIED_GROUP,
    Directive, DisconnectPolicy, EmbodiedEmergencySource, EmbodiedError, EmbodiedSessionChangeKind,
    EmbodiedSessionChangedSignal, HysteresisDecisionKind, Result, SIGNAL_SUFFIX_SESSION_CHANGED,
    SessionListRequest, SessionSnapshot, SessionState, SessionTraceEntry, SessionTraceResponse,
    SetDirectiveToolArgs, TOOL_ATTACH, sanitize_untrusted_text, validate_identifier,
};
use crate::host_port::{EmbodiedHostPort, emit_typed_signal};
use crate::session::control_loop::{LatestPerceptionSlot, spawn_body_control_loop};
use crate::session::dialogue::{DialogueWorkerHandle, format_dialogue_interrupt};
use crate::session::escalation::{EscalationDecision, EscalationGateConfig};
use crate::session::hysteresis::HysteresisPolicy;
use crate::session::state::{
    BodySession, BrainCallGuard, ControlTickContext, KnownLabel, LastDispatchedChunk,
    LoopTaskHandle, ToolLeaseGuard, bodies_bound_to_bot,
};
use crate::session::steady_state::{
    CommittedDecision, ContinuationFingerprints, SteadyStateAction,
};

/// Each admitted notice gets one inbox identity. A timeline outlives both
/// directive revisions and process counters. Keep sensor text out of the key.
fn new_notice_key() -> String {
    format!("embodied:notice:{:032x}", rand::random::<u128>())
}

/// Outcome of `set_directive`: either applied normally or intercepted pre-commit by newer
/// relevant dialogue / pending dialogue tail.
pub(crate) enum DirectiveOutcome {
    Applied(Box<SessionSnapshot>),
    Interrupted(CapabilityOutput),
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

    pub(super) async fn clear_execute_acks_for_body(&self, body_id: &str) {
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

    /// Pushes an incoming atomic `BodyPerceptionFrame` into the Body's Latest-Wins slot and
    /// updates its lightweight `< 1 ms` `BeforeInfer` preview cache (zero network I/O).
    pub(crate) fn on_perception(&self, body_id: &str, frame: BodyPerceptionFrame) {
        let preview = sanitize_untrusted_text(&frame.summary_text, 240);
        let request = self.resume_request(body_id, &frame);
        {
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
            if frame.control_revision > session.control_revision {
                session.axis_commits.clear();
                session.steady_state.reset();
            }
            if let Some((revision, now)) = request
                && session.directive.as_ref().is_some_and(|d| {
                    d.directive_revision == revision && d.expires_at_ms.is_none_or(|end| now < end)
                })
                && session
                    .brain_turn_yield_since_ms
                    .is_some_and(|start| frame.timestamp_ms >= start)
                && frame.sequence > session.last_perception_sequence
            {
                session.release_brain_turn_yield();
            }
            session.control_revision = frame.control_revision;
            session.last_perception_sequence = frame.sequence;
            session.last_perception_at_ms = Some(frame.timestamp_ms);
            session.last_perception_options_empty = frame.options.is_empty();
            session.last_summary_preview = Some(preview);
            // Publish before releasing the session lock. A newly resumed loop
            // must never take a frame that predates this handoff.
            session.perception_slot.push(frame);
        }
    }

    /// A Body can offer control back for two negotiated observation periods.
    /// The push path is the only caller. A read-only sense cannot resume work.
    fn resume_request(&self, body_id: &str, frame: &BodyPerceptionFrame) -> Option<(u64, i64)> {
        let projection = frame.projection.as_ref()?;
        if !projection.request_directive_resume
            || frame.active_execution.is_some()
            || frame.options.is_empty()
            || self.is_cerebellum_active(body_id)
        {
            return None;
        }
        let handshake = self.bodies.handshake(body_id)?;
        if !handshake.supports_projection_context {
            return None;
        }
        let rate = self.session_rate_hz(body_id, Some(&handshake));
        let now = self.now_ms();
        let age = now.saturating_sub(frame.timestamp_ms);
        (0..=2_000 / i64::from(rate))
            .contains(&age)
            .then_some((projection.directive_revision, now))
    }

    /// Tears down any active Bot lease and per-Body session when an operator disables a Body.
    ///
    /// Runs while the live transport socket is still open so an active Body receives `SoftPause`
    /// with its monotonic `directive_revision`, the Bot's `ext:embodied:body` label is cleared,
    /// and `session.changed(Detached)` is emitted before the socket is closed.
    ///
    /// Returns `true` if a `SoftPause` command was already dispatched to the live Body.
    pub(crate) async fn teardown_disabled_body(&self, body_id: &str, reason: &str) -> bool {
        let had_lease = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .is_some_and(|s| s.bound_bot_id.is_some());
        if had_lease {
            let _ = self.detach(None, Some(body_id), None, reason).await;
        }
        self.remove_body_session(body_id).await;
        had_lease
    }

    /// Removes session state and stops the per-Body control loop (called on `embodied.body.remove`
    /// and `embodied.body.set_enabled(false)`).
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
                s.cancel_directive_timer();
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

    /// Attaches specialist `bot_id` as the exclusive write lease holder for `body_id`.
    /// When `explicit_body_id` is omitted, resolves via `label_body_id`, an existing sole lease,
    /// or the sole online available Body so single-body bots can call `attach({})` directly.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn attach(
        self: &Arc<Self>,
        bot_id: &BotId,
        explicit_body_id: Option<&str>,
        label_body_id: Option<&str>,
    ) -> Result<SessionSnapshot> {
        let body_id_owned = if let Some(raw) = explicit_body_id
            .or(label_body_id)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            raw.to_owned()
        } else {
            // Auto-select when exactly one online body is available (either unleased or already
            // leased by this bot); avoid leaking internal operator label keys to the model.
            let online_specs: Vec<String> = self
                .bodies
                .list_specs()
                .into_iter()
                .filter(|spec| spec.enabled && self.bodies.is_online(&spec.id))
                .map(|spec| spec.id)
                .collect();
            let available: Vec<String> = {
                let sessions = self
                    .sessions
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                online_specs
                    .iter()
                    .filter(|id| {
                        sessions
                            .get(id.as_str())
                            .and_then(|s| s.bound_bot_id.as_ref())
                            .is_none_or(|owner| owner == bot_id)
                    })
                    .cloned()
                    .collect()
            };
            match available.as_slice() {
                [only] => only.clone(),
                [] if online_specs.is_empty() => {
                    return Err(EmbodiedError::TemporarilyUnavailable(
                        "no body is currently online; wait for a body to connect before attaching"
                            .to_owned(),
                    ));
                }
                [] => {
                    return Err(EmbodiedError::Conflict(format!(
                        "all online bodies ({}) are currently leased by other sessions",
                        online_specs.join(", ")
                    )));
                }
                many => {
                    return Err(EmbodiedError::InvalidArgument(format!(
                        "multiple bodies are available ({}); specify body_id",
                        many.join(", ")
                    )));
                }
            }
        };
        let body_id = body_id_owned.as_str();
        validate_identifier(body_id, "body")?;
        let body_spec = self
            .bodies
            .get_spec(body_id)
            .ok_or_else(|| EmbodiedError::NotFound(format!("unknown body '{body_id}'")))?;
        if !body_spec.enabled {
            return Err(EmbodiedError::Conflict(format!(
                "body '{body_id}' is currently disabled by operator; wait until it is re-enabled before attaching"
            )));
        }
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

        let default_resolved = self
            .cerebellums
            .resolve_for_session(&body_spec, &handshake)
            .ok()
            .flatten();
        let require_unlock = self.effective_require_safety_unlock(&body_spec, &handshake);
        self.ensure_session_loop(body_id).await;

        let acquisition = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get_mut(body_id).ok_or_else(|| {
                EmbodiedError::Internal("session missing after ensure".to_owned())
            })?;

            if let Some(owner) = &session.bound_bot_id {
                if owner != bot_id {
                    return Err(EmbodiedError::Conflict(format!(
                        "body '{body_id}' is already leased exclusively by bot '{owner}'"
                    )));
                }
                // Release is a control boundary. Replaying it can revoke the
                // very directive the owner is checking, even at the same revision.
                None
            } else {
                session.bound_bot_id = Some(bot_id.clone());
                session.lease_epoch = session.lease_epoch.saturating_add(1);
                session.operator_safety_locked = session.operator_safety_locked || require_unlock;
                session.state = session.idle_or_locked_state();
                session.hold_reason = None;
                session.directive = None;
                session.is_default_activity = false;
                session.directive_revision = session.directive_revision.saturating_add(1);
                session.escalation_gate.reset_for_new_directive();
                session.dialogue.reset_for_new_lease();
                session.bot_turn_active = None;
                session.remote_session_id = format!("sess_{body_id}_{}", self.now_ms());
                let mut wake_default = None;
                if let Some(activity) = handshake.default_activity.as_deref()
                    && let Some(resolved) = default_resolved
                    && session.start_default_activity(activity, self.now_ms())
                {
                    session.last_used_cerebellum_id = Some(resolved.spec.id.clone());
                    wake_default = Some(Arc::clone(&session.perception_slot));
                }
                Some((session.lease_epoch, wake_default))
            }
        };

        if let Some((epoch, wake_default)) = &acquisition {
            self.sync_new_lease(body_id, bot_id, *epoch).await?;
            if let Some(slot) = wake_default {
                slot.wake();
            }
        }
        self.sync_bot_body_label(bot_id, KnownLabel::Observed(label_body_id))
            .await;
        if acquisition.is_some() {
            self.emit_session_changed(body_id, EmbodiedSessionChangeKind::Attached)
                .await;
            info!(bot_id = %bot_id, body_id = %body_id, require_safety_unlock = require_unlock, "Bot attached to Body");
        }
        Ok(self.snapshot_for_body(body_id))
    }

    async fn sync_new_lease(&self, body_id: &str, bot_id: &BotId, epoch: u64) -> Result<()> {
        let sync = async {
            self.sync_control_hold(body_id).await?;
            self.publish_projection_context(body_id).await
        }
        .await;
        // A delayed failure must not roll back a replacement owner or lease.
        if sync.is_err() {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = sessions.get_mut(body_id)
                && session.lease_epoch == epoch
                && session.bound_bot_id.as_ref() == Some(bot_id)
            {
                session.halt_actuation(SessionState::Detached, true, true, None);
                session.bound_bot_id = None;
                session.bot_turn_active = None;
                session.lease_epoch = session.lease_epoch.saturating_add(1);
            }
        }
        sync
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
        let (prev_bot, rev, reset_pair, was_clearable_emergency_hold, idle_activity) = {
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
            let was_clearable_emergency_hold = session.state == SessionState::EmergencyHold
                && (caller_bot.is_none()
                    || (!session.operator_emergency_stop && !session.is_safety_locked()));
            let rev = session.halt_actuation(SessionState::Detached, true, true, None);
            session.lease_epoch = session.lease_epoch.saturating_add(1);
            if caller_bot.is_none() {
                session.operator_safety_locked = false;
                session.operator_emergency_stop = false;
            }
            session.hold_reason = None;
            session.human_takeover_realtime_session_id = None;
            session.human_takeover_floor_epoch = None;
            session.escalation_gate.reset_for_new_directive();
            session.dialogue.reset_for_new_lease();
            session.bot_turn_active = None;
            let idle_activity = session.activity.on_turn_ended(self.now_ms());
            let prev = session.bound_bot_id.take();
            let reset = session
                .last_used_cerebellum_id
                .take()
                .map(|cid| (cid, session.remote_session_id.clone()));
            (
                prev,
                rev,
                reset,
                was_clearable_emergency_hold,
                idle_activity,
            )
        };

        if let Some(event) = idle_activity
            && let Some(handle) = self.bodies.connection_handle(&body_id)
        {
            handle.try_send_activity(event);
        }

        self.stop_dialogue_worker(&body_id).await;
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
                mode: if was_clearable_emergency_hold {
                    BodyControlMode::Release
                } else {
                    BodyControlMode::SoftPause
                },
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
    /// optional `directive_params_schema`, gating on newer relevant dialogue / pending tail,
    /// incrementing `directive_revision`, and starting the S1 loop.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn set_directive(
        self: &Arc<Self>,
        bot_id: &BotId,
        args: SetDirectiveToolArgs,
        label_body_id: Option<&str>,
        invocation_channel: InvocationChannel,
    ) -> Result<DirectiveOutcome> {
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
                let path = err.instance_path().to_string();
                let loc = if path.is_empty() {
                    "params".to_owned()
                } else {
                    format!("params{path}")
                };
                let valid_keys = schema
                    .get("properties")
                    .and_then(Value::as_object)
                    .map(|props| {
                        props
                            .keys()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let hint = if valid_keys.is_empty() {
                    String::new()
                } else {
                    format!(" Valid top-level params keys: {valid_keys}.")
                };
                return Err(EmbodiedError::InvalidArgument(format!(
                    "invalid {loc} for body '{body_id}': {err}.{hint}"
                )));
            }
        }

        let now_ms = self.now_ms();
        let ttl_secs = args.ttl_secs;
        let expires_at_ms = ttl_secs.map(|ttl| {
            now_ms.saturating_add(i64::try_from(ttl.saturating_mul(1_000)).unwrap_or(i64::MAX))
        });

        // Validate resolved Cerebellum compatibility eagerly before entering session write lock.
        let resolved = self
            .cerebellums
            .resolve_for_session(&body_spec, &handshake)?;

        let (_call_guard, next_rev, reset_old, slot, prev_snapshot) = {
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
            if session.state == SessionState::SafetyLocked || session.is_safety_locked() {
                return Err(EmbodiedError::SafetyLocked(format!(
                    "body '{body_id}' is safety-locked; report the lock and wait for clearance before starting motion"
                )));
            }
            if matches!(
                session.state,
                SessionState::PausedByHuman | SessionState::EmergencyHold
            ) {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{body_id}' is in state '{}' and cannot accept a new directive until cleared",
                    session.state
                )));
            }
            let entered_step_seq = (invocation_channel == InvocationChannel::DirectTool)
                .then(|| session.dialogue.begin_brain_call());
            if let Some(step_seen_seq) = entered_step_seq
                && let Some(interrupt) = session.dialogue.check_gate(step_seen_seq, now_ms)
            {
                let text = format_dialogue_interrupt(&body_id, "Directive", &interrupt);
                session.dialogue.end_brain_call();
                return Ok(DirectiveOutcome::Interrupted(CapabilityOutput::error(
                    vec![Part::text(text)],
                )));
            }

            let next_rev = session.directive_revision.saturating_add(1);
            let directive = Directive {
                directive_revision: next_rev,
                intent: args.intent.trim().to_owned(),
                rules: args.rules,
                params: args.params,
                ttl_secs: args.ttl_secs,
                created_at_ms: now_ms,
                expires_at_ms,
            };

            let prev_snapshot = (
                session.state,
                session.directive_revision,
                session.directive.clone(),
                session.is_default_activity,
                session.hold_reason.clone(),
                session.last_used_cerebellum_id.clone(),
            );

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
            session.brain_turn_yield_since_ms = None;
            session.axis_commits.clear();
            session.steady_state.reset();
            session.escalation_gate.reset_for_new_directive();
            session.last_used_cerebellum_id = new_cid;
            if session.active_mutating_tools.is_empty() {
                session.pre_tool_state = None;
                session.state = if resolved.is_some() {
                    SessionState::CerebellumActive
                } else {
                    SessionState::ReadyIdle
                };
            } else {
                session.pre_tool_state = Some(if resolved.is_some() {
                    SessionState::CerebellumActive
                } else {
                    SessionState::ReadyIdle
                });
            }
            let call_guard = entered_step_seq
                .map(|seq| BrainCallGuard::from_entered(&self.sessions, &body_id, seq));
            (
                call_guard,
                next_rev,
                reset_old,
                Arc::clone(&session.perception_slot),
                prev_snapshot,
            )
        };

        // Send projection context before persisting active work; roll back on transport failure.
        if let Err(err) = self.publish_projection_context(&body_id).await {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = sessions.get_mut(&body_id) {
                let (prev_state, prev_rev, prev_dir, prev_default, prev_hold, prev_cid) =
                    prev_snapshot;
                session.state = prev_state;
                session.directive_revision = prev_rev;
                session.directive = prev_dir;
                session.is_default_activity = prev_default;
                session.hold_reason = prev_hold;
                session.last_used_cerebellum_id = prev_cid;
            }
            return Err(err);
        }

        self.arm_directive_timer(&body_id, next_rev, ttl_secs);

        if let Err(error) = self.persist_active_work(&body_id).await {
            warn!(%body_id, %error, "could not persist active work record");
        }
        if let Some((old_cid, old_sid)) = reset_old {
            self.cerebellums.reset_session(&old_cid, &old_sid).await;
        }
        slot.wake();
        self.emit_session_changed(&body_id, EmbodiedSessionChangeKind::DirectiveUpdated)
            .await;
        Ok(DirectiveOutcome::Applied(Box::new(
            self.snapshot_for_body(&body_id),
        )))
    }

    /// Arms (or clears) a cancellable per-directive TTL timer so stage directives expire
    /// deterministically even during perception silence or Brain-only mode (`cerebellum = none`).
    fn arm_directive_timer(
        self: &Arc<Self>,
        body_id: &str,
        expected_revision: u64,
        ttl_secs: Option<u64>,
    ) {
        let timer_cancel = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(body_id) else {
                return;
            };
            if session.directive_revision != expected_revision {
                return;
            }
            session.cancel_directive_timer();
            let Some(secs) = ttl_secs else {
                return;
            };
            let cancel = CancelToken::new();
            session.directive_timer_cancel = Some(cancel.clone());
            (cancel, secs)
        };

        let (cancel, secs) = timer_cancel;
        let coordinator = Arc::clone(self);
        let body_id_owned = body_id.to_owned();
        // Clamp sleep duration to 1 year so extreme `ttl_secs` never overflows Tokio's timer wheel.
        let sleep_dur = Duration::from_secs(secs.min(86_400 * 365));
        tokio::spawn(async move {
            if cancel
                .run_until_cancelled(tokio::time::sleep(sleep_dur))
                .await
                .is_none()
            {
                return;
            }
            let notify_brain =
                coordinator.should_notify_directive_expiry(&body_id_owned, expected_revision);
            coordinator
                .handle_directive_expired(&body_id_owned, expected_revision, notify_brain)
                .await;
        });
    }

    fn should_notify_directive_expiry(&self, body_id: &str, expected_revision: u64) -> bool {
        let last_empty = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(s) = sessions.get(body_id) else {
                return false;
            };
            if s.directive_revision != expected_revision {
                return false;
            }
            s.last_perception_at_ms.is_some() && s.last_perception_options_empty
        };
        if !last_empty {
            return true;
        }
        let Some(body_spec) = self.bodies.get_spec(body_id) else {
            return true;
        };
        let Some(handshake) = self.bodies.handshake(body_id) else {
            return true;
        };
        let is_discrete = handshake.supported_action_modes == [ActionMode::DiscreteChoice]
            || self
                .cerebellums
                .resolve_for_session(&body_spec, &handshake)
                .ok()
                .flatten()
                .is_some_and(|r| r.action_mode == ActionMode::DiscreteChoice);
        !is_discrete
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
        let (rev, control_mode, reset_pair) = {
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
            if !emergency && (session.operator_emergency_stop || session.is_safety_locked()) {
                return Err(EmbodiedError::SafetyLocked(format!(
                    "body '{body_id}' is safety-locked or under an operator emergency stop and requires external clearance"
                )));
            }
            if !emergency && session.state == SessionState::PausedByHuman {
                return Err(EmbodiedError::Conflict(format!(
                    "body '{body_id}' is paused by a person and cannot be resumed remotely"
                )));
            }
            let clearing_brain_emergency =
                !emergency && session.state == SessionState::EmergencyHold;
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
            if clearing_brain_emergency {
                session.hold_reason = None;
            }
            session.escalation_gate.reset_debounce();
            let control_mode = if emergency {
                BodyControlMode::EmergencyHold
            } else if clearing_brain_emergency {
                BodyControlMode::Release
            } else {
                BodyControlMode::SoftPause
            };
            let reset = session
                .last_used_cerebellum_id
                .clone()
                .map(|cid| (cid, session.remote_session_id.clone()));
            (rev, control_mode, reset)
        };

        self.finalize_halt(
            &body_id,
            Some(BodyControlCommand {
                mode: control_mode,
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

    /// Executes a dynamically registered Body System-2 domain tool (`ext_embodied_b_<slug>__*`),
    /// enforcing lease ownership, safety lock, S1 suspension (`BrainToolActive`), and immediate
    /// `CancelToken` preemption on `Emergency` or `PausedByHuman`.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) async fn invoke_body_domain_tool(
        &self,
        bot_id: &BotId,
        body_id: &str,
        tool_name: &str,
        args: Value,
        progress_tx: Option<ToolProgressSender>,
        invocation_channel: InvocationChannel,
        caller_cancel: &CancelToken,
    ) -> Result<CapabilityOutput> {
        let handshake = self.bodies.handshake(body_id);
        let read_only = handshake.as_ref().is_some_and(|h| {
            h.domain_tools
                .iter()
                .any(|tool| tool.name == tool_name && tool.effect.is_read_only())
        });
        let is_non_actuating = handshake
            .as_ref()
            .is_some_and(|h| h.non_actuating_tools.iter().any(|name| name == tool_name));
        let suspends_cerebellum = !read_only && !is_non_actuating;
        let tool_cancel = caller_cancel.child();
        let (call_guard, tool_token_id, control_revision) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let attach_hint = || {
                let attach_tool = encode_remote_capability_name(
                    self.host.source_id(),
                    DEFAULT_EMBODIED_GROUP,
                    TOOL_ATTACH,
                );
                EmbodiedError::Conflict(format!(
                    "body '{body_id}' is not attached; call {attach_tool} first"
                ))
            };
            let session = sessions.get_mut(body_id).ok_or_else(attach_hint)?;
            match session.bound_bot_id.as_ref() {
                None => return Err(attach_hint()),
                Some(owner) if owner != bot_id => {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "bot '{bot_id}' does not own lease on body '{body_id}'"
                    )));
                }
                Some(_) => {}
            }
            if !read_only {
                if session.state == SessionState::SafetyLocked || session.is_safety_locked() {
                    return Err(EmbodiedError::SafetyLocked(format!(
                        "body '{body_id}' is safety-locked; report the lock and wait for clearance before calling '{tool_name}'"
                    )));
                }
                if matches!(
                    session.state,
                    SessionState::EmergencyHold | SessionState::PausedByHuman
                ) {
                    return Err(EmbodiedError::Conflict(format!(
                        "body '{body_id}' is in state '{}' and cannot execute mutating tools (read-only inspection remains available)",
                        session.state
                    )));
                }
            }
            // Only direct LLM tool turns on mutating actions enter `BrainCallGuard` so CLI-bridge
            // scripts and read-only queries can never advance `brain_seen_seq` behind the Brain's back.
            let call_guard = if invocation_channel == InvocationChannel::DirectTool && !read_only {
                let seq = session.dialogue.begin_brain_call();
                Some(BrainCallGuard::from_entered(&self.sessions, body_id, seq))
            } else {
                None
            };
            let token_id = session.next_tool_token_id;
            session.next_tool_token_id = session.next_tool_token_id.saturating_add(1);
            if suspends_cerebellum {
                session.cancel_in_flight_step();
                session.brain_turn_yield_since_ms = None;
                if session.active_mutating_tools.is_empty()
                    && session.state != SessionState::BrainToolActive
                {
                    session.pre_tool_state = Some(session.state);
                }
                session.state = SessionState::BrainToolActive;
                session.steady_state.reset();
                session.active_mutating_tools.insert(token_id);
            }
            session
                .active_tool_cancels
                .insert(token_id, tool_cancel.clone());
            (call_guard, token_id, session.control_revision)
        };
        let dialogue_watermark = call_guard.as_ref().map(|g| g.step_seen_seq);

        let _guard = ToolLeaseGuard {
            sessions: &self.sessions,
            host: &self.host,
            body_id: body_id.to_owned(),
            tool_token_id,
            suspends_cerebellum,
            invocation_channel,
        };

        let (output, body_watermark) = self
            .bodies
            .invoke_domain_tool(
                body_id,
                tool_name,
                control_revision,
                dialogue_watermark,
                args,
                progress_tx,
                &tool_cancel,
            )
            .await?;
        if let Some(seq) = body_watermark
            && let Some(ref guard) = call_guard
        {
            guard.record_surfaced_watermark(seq);
        }
        Ok(output)
    }

    /// Processes an asynchronous hard `BodyEvent` (Gate 3, `Dialogue`, `HumanTakeover`, `SafetyLockChanged`).
    pub(crate) async fn on_body_event(self: &Arc<Self>, body_id: &str, event: BodyEvent) {
        match &event {
            BodyEvent::Dialogue {
                batch_id,
                lines,
                pending,
            } => {
                self.handle_dialogue_event(body_id, batch_id, lines, *pending);
                return;
            }
            BodyEvent::HumanTakeover { active, holder } => {
                self.apply_human_takeover(body_id, *active, holder.as_deref(), None)
                    .await;
                return;
            }
            BodyEvent::SafetyLockChanged { locked, reason } => {
                self.handle_body_safety_lock_changed(body_id, *locked, reason)
                    .await;
                return;
            }
            BodyEvent::Emergency { .. }
            | BodyEvent::Alert { .. }
            | BodyEvent::ExecutionStuck { .. } => {}
        }

        // Gate 3 dispatch via EscalationGate (`dispatch_escalation` atomically handles halting,
        // `body.control`, `work:<body_id>` cleanup, `operator_safety_locked`, and signal emission).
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
            let emergency_source = if matches!(event, BodyEvent::Emergency { .. }) {
                EmbodiedEmergencySource::Body
            } else {
                EmbodiedEmergencySource::Escalation
            };
            self.dispatch_escalation(body_id, esc, emergency_source)
                .await;
        }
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
        let disconnect_policy = hs
            .as_ref()
            .map_or(DisconnectPolicy::Stop, |h| h.disconnect_policy);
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

        let resolved_id = self.resolve_snapshot_cerebellum_id(spec.as_ref(), hs.as_ref());

        let sessions = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = sessions.get(body_id) {
            let active_cerebellum_id = if spec.as_ref().is_some_and(|s| s.cerebellum_disabled) {
                None
            } else {
                session.last_used_cerebellum_id.clone().or(resolved_id)
            };
            SessionSnapshot {
                body_id: body_id.to_owned(),
                display_name,
                kind_label,
                online,
                state: session.state,
                bound_bot_id: session.bound_bot_id.clone(),
                require_safety_unlock,
                safety_locked: session.is_safety_locked(),
                operator_safety_locked: session.operator_safety_locked,
                body_safety_locked: session.body_safety_locked,
                disconnect_policy,
                active_cerebellum_id,
                directive_revision: session.directive_revision,
                directive: session.directive.clone(),
                dynamic_group_name: raw_group,
                namespaced_group_name: ns_group,
                last_perception_sequence: session.last_perception_sequence,
                last_perception_at_ms: session.last_perception_at_ms,
                last_summary_preview: session.last_summary_preview.clone(),
                total_steps: session.total_steps,
                steady_state_continued_ticks: session.steady_state_continued_ticks,
                stale_dropped_steps: session.stale_dropped_steps,
                total_escalations: session.total_escalations,
                hold_reason: session.hold_reason.clone(),
            }
        } else {
            SessionSnapshot {
                body_id: body_id.to_owned(),
                display_name,
                kind_label,
                online,
                state: SessionState::Detached,
                bound_bot_id: None,
                require_safety_unlock,
                safety_locked: require_safety_unlock,
                operator_safety_locked: require_safety_unlock,
                body_safety_locked: false,
                disconnect_policy,
                active_cerebellum_id: resolved_id,
                directive_revision: 0,
                directive: None,
                dynamic_group_name: raw_group,
                namespaced_group_name: ns_group,
                last_perception_sequence: 0,
                last_perception_at_ms: None,
                last_summary_preview: None,
                total_steps: 0,
                steady_state_continued_ticks: 0,
                stale_dropped_steps: 0,
                total_escalations: 0,
                hold_reason: None,
            }
        }
    }

    /// Exports up to `limit` black-box trace ticks from `SessionRecorder`, optionally after
    /// `after_step_sequence` for cursor-based live tailing.
    fn resolve_snapshot_cerebellum_id(
        &self,
        spec: Option<&BodySpec>,
        hs: Option<&BodyHandshake>,
    ) -> Option<String> {
        spec.zip(hs)
            .and_then(|(s, h)| {
                self.cerebellums
                    .resolve_for_session(s, h)
                    .ok()
                    .flatten()
                    .map(|r| r.spec.id)
            })
            .or_else(|| {
                spec.filter(|s| !s.cerebellum_disabled)
                    .and_then(|s| s.default_cerebellum_id.clone())
            })
    }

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

    /// Live-reconciles an active Body session after an operator changes its Cerebellum binding
    /// (zero-downtime model swap or switch to/from Brain-only mode).
    pub(crate) async fn on_cerebellum_binding_changed(&self, body_id: &str) {
        let Some(body_spec) = self.bodies.get_spec(body_id) else {
            return;
        };
        let handshake = self.bodies.handshake(body_id);
        let resolved_id = handshake
            .as_ref()
            .and_then(|hs| {
                self.cerebellums
                    .resolve_for_session(&body_spec, hs)
                    .ok()
                    .flatten()
                    .map(|r| r.spec.id)
            })
            .or_else(|| {
                (!body_spec.cerebellum_disabled)
                    .then(|| body_spec.default_cerebellum_id.clone())
                    .flatten()
            });

        let (reset_old, soft_pause_rev, wake_slot, changed) = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(body_id) else {
                return;
            };
            let prev_cid = session.last_used_cerebellum_id.clone();
            let cid_changed = prev_cid != resolved_id;
            let reset_old = match (prev_cid, &resolved_id) {
                (Some(old), Some(new)) if old != *new => {
                    Some((old, session.remote_session_id.clone()))
                }
                (Some(old), None) => Some((old, session.remote_session_id.clone())),
                _ => None,
            };

            let mut soft_pause_rev = None;
            let mut wake_slot = None;
            let mut state_changed = false;

            if cid_changed {
                session.cancel_in_flight_step();
                session.axis_commits.clear();
                session.last_used_cerebellum_id.clone_from(&resolved_id);
            }

            if resolved_id.is_none() {
                if session.state == SessionState::CerebellumActive {
                    session.state = session.idle_or_locked_state();
                    soft_pause_rev = Some(session.directive_revision);
                    state_changed = true;
                }
            } else if session.bound_bot_id.is_some()
                && !session.is_safety_locked()
                && session.state == SessionState::ReadyIdle
            {
                if session.directive.is_some() {
                    session.state = SessionState::CerebellumActive;
                    wake_slot = Some(Arc::clone(&session.perception_slot));
                    state_changed = true;
                } else if let Some(activity) = handshake
                    .as_ref()
                    .and_then(|hs| hs.default_activity.as_deref())
                    && session.start_default_activity(activity, self.now_ms())
                {
                    wake_slot = Some(Arc::clone(&session.perception_slot));
                    state_changed = true;
                }
            } else if cid_changed && session.state == SessionState::CerebellumActive {
                wake_slot = Some(Arc::clone(&session.perception_slot));
            }

            (
                reset_old,
                soft_pause_rev,
                wake_slot,
                cid_changed || state_changed,
            )
        };

        if let Some((old_cid, remote_sess)) = reset_old {
            self.cerebellums.reset_session(&old_cid, &remote_sess).await;
        }
        if let Some(rev) = soft_pause_rev
            && let Some(handle) = self.bodies.connection_handle(body_id)
        {
            let _ = handle
                .control(BodyControlCommand {
                    mode: BodyControlMode::SoftPause,
                    directive_revision: rev,
                    reason: "operator switched body to Brain-only mode".to_owned(),
                })
                .await;
        }
        if let Some(slot) = wake_slot {
            slot.wake();
        }
        if changed {
            self.emit_session_changed(body_id, EmbodiedSessionChangeKind::DirectiveUpdated)
                .await;
        }
    }

    /// Reconciles every active Body session after global `mode_defaults` or a Cerebellum record changes.
    pub(crate) async fn on_all_cerebellum_bindings_changed(&self) {
        let body_ids: Vec<String> = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.keys().cloned().collect()
        };
        for body_id in body_ids {
            self.on_cerebellum_binding_changed(&body_id).await;
        }
    }

    /// Stops all per-Body control loops, directive timers, and dialogue workers cleanly on daemon shutdown.
    pub(crate) async fn shutdown_all(&self) {
        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for s in sessions.values_mut() {
                s.cancel_directive_timer();
            }
        }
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

    // -----------------------------------------------------------------------
    // Internal Helpers Used by `control_loop.rs` & Submodules
    // -----------------------------------------------------------------------

    pub(crate) fn effective_max_rate_hz(&self, body_id: &str) -> u32 {
        self.session_rate_hz(body_id, self.bodies.handshake(body_id).as_ref())
    }

    fn session_rate_hz(&self, body_id: &str, handshake: Option<&BodyHandshake>) -> u32 {
        let cfg_cap = self
            .runtime_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .default_max_rate_hz;
        let spec_override = self
            .bodies
            .get_spec(body_id)
            .and_then(|s| s.max_rate_hz_override);
        let hs_rate = handshake.map(|h| h.max_rate_hz);
        spec_override
            .or(hs_rate)
            .unwrap_or(cfg_cap)
            .clamp(1, cfg_cap.max(1))
    }

    #[allow(clippy::too_many_lines)]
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
        let (
            directive,
            remote_session_id,
            step_cancel,
            rtc_frozen_prefix,
            recent_steps,
            axis_commits,
        ) = {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get(body_id)?;
            if session.state != SessionState::CerebellumActive || session.is_safety_locked() {
                return None;
            }
            let directive = session.directive.clone()?;
            let recent_steps = session.recorder.recent_trajectory_runs(
                directive.directive_revision,
                now_ms,
                15_000,
                6,
            );
            (
                directive,
                session.remote_session_id.clone(),
                session.active_step_cancel.clone(),
                session.compute_rtc_frozen_prefix(now_ms),
                recent_steps,
                session.axis_commits.clone(),
            )
        };

        // Check Directive TTL expiration before skipping empty options or invoking remote Cerebellum.
        // When a discrete Body currently exposes no actionable options (e.g., offline lobby or
        // docked standby), retire the expired directive silently without waking the Brain.
        if let Some(exp) = directive.expires_at_ms
            && now_ms >= exp
        {
            let body_inactive = frame.options.is_empty()
                && (handshake.supported_action_modes == [ActionMode::DiscreteChoice]
                    || self
                        .cerebellums
                        .resolve_for_session(&body_spec, &handshake)
                        .ok()
                        .flatten()
                        .is_some_and(|r| r.action_mode == ActionMode::DiscreteChoice));
            self.handle_directive_expired(body_id, directive.directive_revision, !body_inactive)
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

        let resolved = match self.cerebellums.resolve_for_session(&body_spec, &handshake) {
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
            remote_session_id,
            step_cancel,
            rtc_frozen_prefix,
            recent_steps,
            axis_commits,
        })
    }

    /// Checks whether the current perception tick can continue holding the committed decision in
    /// steady-state, single-option quiet, or event-driven cruise mode without invoking the remote
    /// Cerebellum.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_steady_state_continuation(
        &self,
        body_id: &str,
        mode: ActionMode,
        directive_revision: u64,
        control_revision: u64,
        cerebellum_id: &str,
        fingerprints: ContinuationFingerprints,
        options: &[crate::contract::DiscreteOption],
        decision_axes: &[crate::contract::DecisionAxisSpec],
        active_execution: Option<&crate::contract::ActiveExecution>,
    ) -> SteadyStateAction {
        let now_ms = self.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(s) = sessions.get_mut(body_id) else {
            return SteadyStateAction::EvaluateRemote;
        };
        if s.state != SessionState::CerebellumActive
            || s.is_safety_locked()
            || s.directive_revision != directive_revision
            || s.control_revision != control_revision
        {
            s.steady_state.reset();
            return SteadyStateAction::EvaluateRemote;
        }
        let action = s.steady_state.check_continuation(
            mode,
            directive_revision,
            control_revision,
            cerebellum_id,
            fingerprints,
            options,
            decision_axes,
            active_execution,
            s.escalation_gate.has_pending(),
            now_ms,
        );
        match action {
            SteadyStateAction::EvaluateRemote => SteadyStateAction::EvaluateRemote,
            SteadyStateAction::CoastSilent => {
                s.steady_state_continued_ticks = s.steady_state_continued_ticks.saturating_add(1);
                SteadyStateAction::CoastSilent
            }
            SteadyStateAction::CoastWithKeepalive {
                record_entry_trace,
                mode: coast_mode,
                decision,
                ..
            } => {
                s.steady_state_continued_ticks = s.steady_state_continued_ticks.saturating_add(1);
                let step_sequence = record_entry_trace.then(|| {
                    s.step_sequence = s.step_sequence.saturating_add(1);
                    s.step_sequence
                });
                SteadyStateAction::CoastWithKeepalive {
                    step_sequence,
                    record_entry_trace,
                    mode: coast_mode,
                    decision,
                }
            }
        }
    }

    /// Atomically commits `step_sequence`, `total_steps`, and `last_used_cerebellum_id` right
    /// before invoking the Cerebellum driver on a non-coasted tick.
    pub(crate) fn commit_cerebellum_step_sequence(
        &self,
        body_id: &str,
        directive_revision: u64,
        cerebellum_id: &str,
    ) -> Option<u64> {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = sessions.get_mut(body_id)?;
        if s.state != SessionState::CerebellumActive
            || s.is_safety_locked()
            || s.directive_revision != directive_revision
        {
            return None;
        }
        s.step_sequence = s.step_sequence.saturating_add(1);
        s.total_steps = s.total_steps.saturating_add(1);
        s.last_used_cerebellum_id = Some(cerebellum_id.to_owned());
        Some(s.step_sequence)
    }

    /// Advances or starts the steady-state, single-option quiet, and cruise continuation streaks
    /// after a clean, non-escalating Cerebellum tick.
    pub(crate) fn record_steady_state_sample(
        &self,
        body_id: &str,
        fingerprints: ContinuationFingerprints,
        decision: CommittedDecision,
        active_execution: Option<&crate::contract::ActiveExecution>,
    ) {
        let now_ms = self.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = sessions.get_mut(body_id) {
            if s.state == SessionState::CerebellumActive
                && !s.is_safety_locked()
                && s.directive_revision == decision.directive_revision
                && s.control_revision == decision.control_revision
                && !s.escalation_gate.has_pending()
            {
                s.steady_state
                    .record_decision(fingerprints, decision, active_execution, now_ms);
            } else {
                s.steady_state.reset();
            }
        }
    }

    /// Clears steady-state tracking so the next perception evaluates the Cerebellum freshly.
    pub(crate) fn reset_steady_state(&self, body_id: &str) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = sessions.get_mut(body_id) {
            s.steady_state.reset();
        }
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

    /// Updates `last_used_cerebellum_id` when failover executes a different Cerebellum than initially resolved.
    pub(crate) fn record_executed_cerebellum(
        &self,
        body_id: &str,
        expected_directive_rev: u64,
        cerebellum_id: &str,
    ) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = sessions.get_mut(body_id)
            && s.directive_revision == expected_directive_rev
        {
            s.last_used_cerebellum_id = Some(cerebellum_id.to_owned());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_cerebellum_step(
        &self,
        resolved: &ResolvedCerebellum,
        handshake: &BodyHandshake,
        req: &CerebellumStepRequest,
        remote_session_id: &str,
        default_timeout_ms: u64,
        circuit_breaker_threshold: u32,
        cancel: &CancelToken,
    ) -> std::result::Result<CerebellumStepResponse, StepExecutionError> {
        self.cerebellums
            .execute_step(
                resolved,
                handshake,
                req,
                remote_session_id,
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

    pub(crate) fn current_revisions_and_state(
        &self,
        body_id: &str,
    ) -> (u64, SessionState, Option<u64>) {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .map_or((0, SessionState::Detached, None), |s| {
                (s.directive_revision, s.state, Some(s.control_revision))
            })
    }

    pub(crate) fn is_cerebellum_active(&self, body_id: &str) -> bool {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(body_id)
            .is_some_and(|s| s.state == SessionState::CerebellumActive && !s.is_safety_locked())
    }

    /// Marks the bound specialist Bot as actively inside an inference turn so Turn-Scoped Brain
    /// Yield applies to actuating domain tools invoked during this turn, and pushes a sideband
    /// `body.activity(thinking)` milestone to each attached Body.
    pub(crate) fn on_bot_turn_started(&self, bot_id: &BotId) {
        let now_ms = self.now_ms();
        let outbound: Vec<(String, crate::contract::BodyActivityEvent)> = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions
                .iter_mut()
                .filter(|(_, s)| s.bound_bot_id.as_ref() == Some(bot_id))
                .filter_map(|(body_id, s)| {
                    s.bot_turn_active = Some(true);
                    s.activity
                        .on_turn_started(now_ms)
                        .map(|ev| (body_id.clone(), ev))
                })
                .collect()
        };
        for (body_id, event) in outbound {
            if let Some(handle) = self.bodies.connection_handle(&body_id) {
                handle.try_send_activity(event);
            }
        }
    }

    /// Forwards coalesced `SignalTopic::Stream` frames for an attached specialist Bot into
    /// fire-and-forget `body.activity` telemetry without ever leaking raw reasoning/text payloads.
    pub(crate) fn on_bot_stream_frame(&self, bot_id: &BotId, turn_id: u64, frame: &StreamFrame) {
        let now_ms = self.now_ms();
        let outbound: Vec<(String, crate::contract::BodyActivityEvent)> = {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions
                .iter_mut()
                .filter(|(_, s)| s.bound_bot_id.as_ref() == Some(bot_id))
                .filter_map(|(body_id, s)| {
                    s.activity
                        .on_stream_frame(turn_id, frame, now_ms)
                        .map(|ev| (body_id.clone(), ev))
                })
                .collect()
        };
        for (body_id, event) in outbound {
            if let Some(handle) = self.bodies.connection_handle(&body_id) {
                handle.try_send_activity(event);
            }
        }
    }

    /// Releases Turn-Scoped Brain Yield immediately when the bound specialist Bot finishes its
    /// turn (`Idle`, `Failed`, or `Cancelled`) so System-1 resumes seamlessly without ever getting
    /// stuck paused, and emits sideband `body.activity(idle)`.
    pub(crate) fn on_bot_turn_ended(&self, bot_id: &BotId) {
        let now_ms = self.now_ms();
        let mut slots_to_wake: Vec<Arc<LatestPerceptionSlot>> = Vec::new();
        let mut outbound: Vec<(String, crate::contract::BodyActivityEvent)> = Vec::new();
        {
            let mut sessions = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (body_id, s) in sessions
                .iter_mut()
                .filter(|(_, s)| s.bound_bot_id.as_ref() == Some(bot_id))
            {
                s.bot_turn_active = Some(false);
                if s.release_brain_turn_yield() {
                    slots_to_wake.push(Arc::clone(&s.perception_slot));
                }
                if let Some(ev) = s.activity.on_turn_ended(now_ms) {
                    outbound.push((body_id.clone(), ev));
                }
            }
        }
        for slot in slots_to_wake {
            slot.wake();
        }
        for (body_id, event) in outbound {
            if let Some(handle) = self.bodies.connection_handle(&body_id) {
                handle.try_send_activity(event);
            }
        }
    }

    /// Returns remaining milliseconds until a Turn-Scoped Brain Yield expires (if any), and
    /// immediately expires/resumes System-1 when the deadline has already passed.
    pub(crate) fn poll_brain_turn_yield_wait_ms(&self, body_id: &str) -> Option<u64> {
        let now_ms = self.now_ms();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get_mut(body_id)?;
        let until_ms = session.brain_turn_yield_deadline()?;
        if !session.active_mutating_tools.is_empty() {
            return None;
        }
        if now_ms >= until_ms {
            let _ = session.release_brain_turn_yield();
            return Some(0);
        }
        u64::try_from(until_ms.saturating_sub(now_ms)).ok()
    }

    /// Atomically validates that the session is still in `CerebellumActive`, unlocked, and on the
    /// exact `(expected_directive_rev, expected_control_rev)` before allocating an `execute_sequence`.
    pub(crate) fn claim_execute_sequence_if_active(
        &self,
        body_id: &str,
        expected_directive_rev: u64,
        expected_control_rev: u64,
    ) -> Option<u64> {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = sessions.get_mut(body_id)?;
        if s.state != SessionState::CerebellumActive
            || s.is_safety_locked()
            || s.directive_revision != expected_directive_rev
            || s.control_revision != expected_control_rev
        {
            return None;
        }
        s.execute_sequence = s.execute_sequence.saturating_add(1);
        Some(s.execute_sequence)
    }

    pub(crate) fn claim_execute_sequence_and_axes_if_active(
        &self,
        body_id: &str,
        expected_directive_rev: u64,
        expected_control_rev: u64,
        next_axis_commits: BTreeMap<String, crate::session::hysteresis::CommittedAxisValue>,
    ) -> Option<u64> {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s = sessions.get_mut(body_id)?;
        if s.state != SessionState::CerebellumActive
            || s.is_safety_locked()
            || s.directive_revision != expected_directive_rev
            || s.control_revision != expected_control_rev
        {
            return None;
        }
        s.axis_commits = next_axis_commits;
        s.execute_sequence = s.execute_sequence.saturating_add(1);
        Some(s.execute_sequence)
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
        exhausted: bool,
    ) {
        self.record_trace(
            body_id,
            SessionTraceEntry {
                usage: None,
                axis_choices: BTreeMap::new(),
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
        // Halt and escalate whenever all available Cerebellum candidates (primary + fallback) are exhausted.
        if exhausted {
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

    pub(super) async fn emit_session_changed(
        &self,
        body_id: &str,
        change: EmbodiedSessionChangeKind,
    ) {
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

    pub(super) async fn finalize_halt(
        &self,
        body_id: &str,
        stop_cmd: Option<BodyControlCommand>,
        reset_pair: Option<(String, String)>,
    ) {
        const CONTROL_ACK_BARRIER_TIMEOUT_MS: u64 = 1_500;
        if let Some(cmd) = stop_cmd
            && let Some(handle) = self.bodies.connection_handle(body_id)
        {
            let target_rev = cmd.directive_revision;
            let ack_rx = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(body_id)
                .map(|s| s.control_ack_tx.subscribe());
            let start_gen = ack_rx.as_ref().map_or(0, |rx| rx.borrow().1);
            if handle.control(cmd).await.is_ok()
                && let Some(mut rx) = ack_rx
            {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(CONTROL_ACK_BARRIER_TIMEOUT_MS),
                    rx.wait_for(|&(acked_rev, conn_gen)| {
                        conn_gen != start_gen || acked_rev >= target_rev
                    }),
                )
                .await;
            }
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

    pub(super) fn effective_require_safety_unlock(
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

    pub(super) fn resolve_target_body(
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
