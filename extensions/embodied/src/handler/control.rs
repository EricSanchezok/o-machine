// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane RPC dispatcher (`<namespace>.*`) with 3-tier authorization (`ReadOnly`,
//! `SafetyTighten`, `OperatorOnly`).

use std::sync::atomic::Ordering;

use proto::Value;
use proto::actor::Actor;
use sdk::ExtensionCallContext;

use crate::cerebellum::builtin_cerebellum_catalog;
use crate::contract::{
    BodyBindCerebellumRequest, BodyIdRequest, BodyListRequest, BodyListResponse, BodyPatchRequest,
    BodySafetyLockRequest, BodySenseRpcRequest, BodySetEnabledRequest, BodyTokenCreateResponse,
    BodyUpsertRequest, CONTROL_BODY_BIND_CEREBELLUM, CONTROL_BODY_GET, CONTROL_BODY_LIST,
    CONTROL_BODY_LOCK, CONTROL_BODY_PATCH, CONTROL_BODY_REMOVE, CONTROL_BODY_SENSE,
    CONTROL_BODY_SET_ENABLED, CONTROL_BODY_TOKEN_CREATE, CONTROL_BODY_TOKEN_REVOKE,
    CONTROL_BODY_UNLOCK, CONTROL_BODY_UPSERT, CONTROL_CEREBELLUM_CATALOG,
    CONTROL_CEREBELLUM_DISCOVER_MODELS, CONTROL_CEREBELLUM_GET, CONTROL_CEREBELLUM_LIST,
    CONTROL_CEREBELLUM_PATCH, CONTROL_CEREBELLUM_REMOVE, CONTROL_CEREBELLUM_TEST,
    CONTROL_CEREBELLUM_UPSERT, CONTROL_SESSION_DETACH, CONTROL_SESSION_EMERGENCY_STOP,
    CONTROL_SESSION_INSPECT, CONTROL_SESSION_LIST, CONTROL_SESSION_TRACE, CONTROL_STATUS,
    CONTROL_TEST_CONFIG, CerebellumDiscoverModelsRequest, CerebellumIdRequest,
    CerebellumListRequest, CerebellumPatchRequest, CerebellumTestRequest, CerebellumUpsertRequest,
    DEFAULT_EMBODIED_GROUP, EMBODIED_CONTROL_NAMESPACE, EmbodiedError, EmbodiedStatusReport,
    RemoveResponse, Result, SessionDetachRequest, SessionEmergencyStopRequest,
    SessionEmergencyStopResponse, SessionListRequest, SessionListResponse, SessionTraceRequest,
};
use crate::handler::{EmbodiedManager, decode_args, encode_value};
use crate::host_port::EmbodiedHostPort as _;

/// Authorization tier enforced per Control Plane action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlAccessTier {
    /// Read-only inspection or sensory capture (`Actor::Control` or `Actor::Extension`).
    ReadOnly,
    /// Safety-tightening emergency / lock / detach (`Actor::Control` or authorized `Actor::Extension`).
    SafetyTighten,
    /// Security-sensitive mutation, unlocking, or credential minting (strictly `Actor::Control`).
    OperatorOnly,
}

fn control_access_tier(action: &str) -> ControlAccessTier {
    match action {
        CONTROL_STATUS
        | CONTROL_TEST_CONFIG
        | CONTROL_CEREBELLUM_CATALOG
        | CONTROL_CEREBELLUM_DISCOVER_MODELS
        | CONTROL_CEREBELLUM_LIST
        | CONTROL_CEREBELLUM_GET
        | CONTROL_BODY_LIST
        | CONTROL_BODY_GET
        | CONTROL_BODY_SENSE
        | CONTROL_SESSION_LIST
        | CONTROL_SESSION_INSPECT
        | CONTROL_SESSION_TRACE => ControlAccessTier::ReadOnly,
        CONTROL_BODY_LOCK | CONTROL_SESSION_DETACH | CONTROL_SESSION_EMERGENCY_STOP => {
            ControlAccessTier::SafetyTighten
        }
        _ => ControlAccessTier::OperatorOnly,
    }
}

impl EmbodiedManager {
    /// Completes runtime teardown for a disabled Body: detaches any active lease with `SoftPause`
    /// while the live socket is still open, removes session state, stops connectors/sockets,
    /// clears skills & unmounts dynamic capability group, and syncs capabilities/skills to `oms`.
    async fn finalize_body_disable(&self, body_id: &str, reason: &str) {
        let sent_soft_pause = self.sessions.teardown_disabled_body(body_id, reason).await;
        let (caps_changed, skills_changed) = self
            .bodies
            .disconnect_and_unmount(body_id, reason, !sent_soft_pause)
            .await;
        self.reap_slow_worker(body_id).await;
        if caps_changed {
            self.sync_all_capabilities().await;
        }
        if skills_changed {
            self.sync_all_skills().await;
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn handle_control_action(
        &self,
        action: &str,
        payload: Value,
        ctx: &ExtensionCallContext,
    ) -> Result<Value> {
        let ns_label = self
            .control_namespace
            .as_deref()
            .unwrap_or(EMBODIED_CONTROL_NAMESPACE);
        match control_access_tier(action) {
            ControlAccessTier::ReadOnly | ControlAccessTier::SafetyTighten => match ctx.actor() {
                Some(Actor::Control { .. } | Actor::Extension { .. }) => {}
                Some(other) => {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "control action '{ns_label}.{action}' requires Control or Extension actor (got {})",
                        other.label()
                    )));
                }
                None => {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "control action '{ns_label}.{action}' requires an authenticated Control or Extension actor"
                    )));
                }
            },
            ControlAccessTier::OperatorOnly => match ctx.actor() {
                Some(Actor::Control { .. }) => {}
                Some(other) => {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "operator control action '{ns_label}.{action}' requires operator Control actor (got {})",
                        other.label()
                    )));
                }
                None => {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "operator control action '{ns_label}.{action}' requires an authenticated operator Control actor"
                    )));
                }
            },
        }

        let caller_ext_id = match ctx.actor() {
            Some(Actor::Extension { id, .. }) => Some(id.as_str()),
            _ => None,
        };

        match action {
            CONTROL_STATUS => {
                let cfg = self
                    .runtime_config
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let ws_addr = self.ws_bound_addr().await.map(|a| a.to_string());
                let report = EmbodiedStatusReport {
                    source_id: self.gateway_port.source_id().to_string(),
                    control_namespace: self.control_namespace.clone(),
                    config_revision: self.config_revision.load(Ordering::Acquire),
                    ws_listen_addr: ws_addr,
                    base_group: DEFAULT_EMBODIED_GROUP.to_owned(),
                    cerebellum_count: self.cerebellums.count(),
                    body_count: self.bodies.body_count(),
                    online_body_count: self.bodies.online_body_count(),
                    active_session_count: self.sessions.active_session_count(),
                    dynamic_group_count: self.bodies.dynamic_group_count(),
                    mode_defaults: self.cerebellums.mode_defaults(),
                    disconnect_grace_secs: cfg.disconnect_grace_secs,
                    default_max_rate_hz: cfg.default_max_rate_hz,
                    force_require_safety_unlock: cfg.force_require_safety_unlock,
                };
                encode_value(report)
            }
            CONTROL_TEST_CONFIG => encode_value(self.build_doctor_report().await),
            CONTROL_CEREBELLUM_CATALOG => encode_value(builtin_cerebellum_catalog()),
            CONTROL_CEREBELLUM_DISCOVER_MODELS => {
                let req: CerebellumDiscoverModelsRequest = decode_args(payload)?;
                if req.endpoint.is_some() && !matches!(ctx.actor(), Some(Actor::Control { .. })) {
                    return Err(EmbodiedError::Unauthorized(format!(
                        "custom endpoint override on '{ns_label}.{CONTROL_CEREBELLUM_DISCOVER_MODELS}' requires operator Control actor"
                    )));
                }
                let resp = self.cerebellums.discover_models(&req, ctx.cancel()).await?;
                encode_value(resp)
            }
            CONTROL_CEREBELLUM_LIST => {
                let req: CerebellumListRequest = decode_args(payload)?;
                encode_value(self.cerebellums.list(&req))
            }
            CONTROL_CEREBELLUM_GET => {
                let req: CerebellumIdRequest = decode_args(payload)?;
                encode_value(self.cerebellums.get(&req.id)?)
            }
            CONTROL_CEREBELLUM_UPSERT => {
                let req: CerebellumUpsertRequest = decode_args(payload)?;
                let affects_defaults = req.set_default_for_mode.is_some();
                let summary = self.cerebellums.upsert(req).await?;
                if affects_defaults {
                    self.sessions.on_all_cerebellum_bindings_changed().await;
                }
                encode_value(summary)
            }
            CONTROL_CEREBELLUM_PATCH => {
                let req: CerebellumPatchRequest = decode_args(payload)?;
                let affects_bindings =
                    req.set_default_for_mode.is_some() || req.clear_default_for_mode.is_some();
                let summary = self.cerebellums.patch(req).await?;
                if affects_bindings {
                    self.sessions.on_all_cerebellum_bindings_changed().await;
                }
                encode_value(summary)
            }
            CONTROL_CEREBELLUM_REMOVE => {
                let req: CerebellumIdRequest = decode_args(payload)?;
                let removed = self.cerebellums.remove(&req.id).await?;
                if removed {
                    self.sessions.on_all_cerebellum_bindings_changed().await;
                }
                encode_value(RemoveResponse {
                    id: req.id,
                    removed,
                })
            }
            CONTROL_CEREBELLUM_TEST => {
                let req: CerebellumTestRequest = decode_args(payload)?;
                let default_timeout = self
                    .runtime_config
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .default_cerebellum_timeout_ms;
                let report = self
                    .cerebellums
                    .test_request(req, default_timeout, ctx.cancel())
                    .await?;
                encode_value(report)
            }
            CONTROL_BODY_LIST => {
                let req: BodyListRequest = decode_args(payload)?;
                let specs = self.bodies.list_specs();
                let mut bodies = Vec::with_capacity(specs.len());
                for s in specs {
                    let summary = self.build_body_summary(&s.id)?;
                    if req.enabled.is_some_and(|e| summary.spec.enabled != e) {
                        continue;
                    }
                    if req.online.is_some_and(|o| summary.online != o) {
                        continue;
                    }
                    if req.state.is_some_and(|st| summary.session.state != st) {
                        continue;
                    }
                    if req
                        .bot_id
                        .as_ref()
                        .is_some_and(|b| summary.session.bound_bot_id.as_ref() != Some(b))
                    {
                        continue;
                    }
                    bodies.push(summary);
                }
                encode_value(BodyListResponse { bodies })
            }
            CONTROL_BODY_GET => {
                let req: BodyIdRequest = decode_args(payload)?;
                encode_value(self.build_body_summary(&req.body_id)?)
            }
            CONTROL_BODY_UPSERT => {
                let req: BodyUpsertRequest = decode_args(payload)?;
                let spec = self.bodies.upsert(req).await?;
                if spec.enabled {
                    self.sessions.on_cerebellum_binding_changed(&spec.id).await;
                } else {
                    self.finalize_body_disable(&spec.id, "body disabled by operator")
                        .await;
                }
                encode_value(self.build_body_summary(&spec.id)?)
            }
            CONTROL_BODY_PATCH => {
                let req: BodyPatchRequest = decode_args(payload)?;
                let spec = self.bodies.patch(req).await?;
                if spec.enabled {
                    self.sessions.on_cerebellum_binding_changed(&spec.id).await;
                } else {
                    self.finalize_body_disable(&spec.id, "body disabled by operator")
                        .await;
                }
                encode_value(self.build_body_summary(&spec.id)?)
            }
            CONTROL_BODY_SET_ENABLED => {
                let req: BodySetEnabledRequest = decode_args(payload)?;
                let spec = self.bodies.set_enabled(&req.body_id, req.enabled).await?;
                if !spec.enabled {
                    self.finalize_body_disable(&spec.id, "body disabled by operator")
                        .await;
                }
                encode_value(self.build_body_summary(&spec.id)?)
            }
            CONTROL_BODY_REMOVE => {
                let req: BodyIdRequest = decode_args(payload)?;
                self.sessions.remove_body_session(&req.body_id).await;
                let (removed, group_removed) = self.bodies.remove(&req.body_id).await?;
                self.reap_slow_worker(&req.body_id).await;
                if group_removed {
                    self.sync_all_capabilities().await;
                }
                self.sync_all_skills().await;
                encode_value(RemoveResponse {
                    id: req.body_id,
                    removed,
                })
            }
            CONTROL_BODY_BIND_CEREBELLUM => {
                let req: BodyBindCerebellumRequest = decode_args(payload)?;
                let spec = self
                    .bodies
                    .bind_cerebellum(&req.body_id, req.cerebellum_id)
                    .await?;
                self.sessions.on_cerebellum_binding_changed(&spec.id).await;
                encode_value(self.build_body_summary(&spec.id)?)
            }
            CONTROL_BODY_TOKEN_CREATE => {
                let req: BodyIdRequest = decode_args(payload)?;
                let raw_token = self.bodies.create_token(&req.body_id).await?;
                let ws_url = self
                    .ws_bound_addr()
                    .await
                    .map(|addr| format!("ws://{addr}/v1/body"));
                encode_value(BodyTokenCreateResponse {
                    body_id: req.body_id,
                    bearer_token: (*raw_token).clone(),
                    ws_url,
                })
            }
            CONTROL_BODY_TOKEN_REVOKE => {
                let req: BodyIdRequest = decode_args(payload)?;
                let removed = self.bodies.revoke_token(&req.body_id).await?;
                encode_value(RemoveResponse {
                    id: req.body_id,
                    removed,
                })
            }
            CONTROL_BODY_UNLOCK => {
                let req: BodySafetyLockRequest = decode_args(payload)?;
                encode_value(self.sessions.unlock_body(&req.body_id, req.reason).await?)
            }
            CONTROL_BODY_LOCK => {
                let req: BodySafetyLockRequest = decode_args(payload)?;
                let reason = req.reason.or_else(|| {
                    caller_ext_id.map(|ext| format!("safety lock by extension '{ext}'"))
                });
                encode_value(self.sessions.lock_body(&req.body_id, reason).await?)
            }
            CONTROL_BODY_SENSE => {
                let req: BodySenseRpcRequest = decode_args(payload)?;
                let resp = self
                    .sessions
                    .sense_body(
                        &req.body_id,
                        req.include_media,
                        req.stream_ids,
                        ctx.cancel(),
                    )
                    .await?;
                encode_value(resp)
            }
            CONTROL_SESSION_LIST => {
                let req: SessionListRequest = decode_args(payload)?;
                encode_value(SessionListResponse {
                    sessions: self.sessions.list_snapshots(&req),
                })
            }
            CONTROL_SESSION_INSPECT => {
                let req: BodyIdRequest = decode_args(payload)?;
                if self.bodies.get_spec(&req.body_id).is_none() {
                    return Err(EmbodiedError::NotFound(format!(
                        "unknown body '{}'",
                        req.body_id
                    )));
                }
                encode_value(self.sessions.snapshot_for_body(&req.body_id))
            }
            CONTROL_SESSION_TRACE => {
                let req: SessionTraceRequest = decode_args(payload)?;
                let trace = self.sessions.session_trace(
                    &req.body_id,
                    req.limit.unwrap_or(50),
                    req.after_step_sequence,
                )?;
                encode_value(trace)
            }
            CONTROL_SESSION_DETACH => {
                let req: SessionDetachRequest = decode_args(payload)?;
                let reason = req.reason.unwrap_or_else(|| {
                    caller_ext_id.map_or_else(
                        || "operator detach".to_owned(),
                        |ext| format!("detach by extension '{ext}'"),
                    )
                });
                let snap = self
                    .sessions
                    .detach(None, Some(&req.body_id), None, &reason)
                    .await?;
                encode_value(snap)
            }
            CONTROL_SESSION_EMERGENCY_STOP => {
                let req: SessionEmergencyStopRequest = decode_args(payload)?;
                let reason = req.reason.or_else(|| {
                    caller_ext_id.map(|ext| format!("emergency stop by extension '{ext}'"))
                });
                let stopped_bodies = self
                    .sessions
                    .operator_emergency_stop(req.body_id.as_deref(), reason)
                    .await?;
                encode_value(SessionEmergencyStopResponse { stopped_bodies })
            }
            other => Err(EmbodiedError::NotFound(format!(
                "unknown embodied control action '{other}'"
            ))),
        }
    }
}
