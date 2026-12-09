// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `<namespace>.*` Control Plane client (`RealtimeControlClient` and
//! [`RealtimeControlHandle`]) sharing exact [`crate::contract`] DTOs with [`crate::RealtimeManager`]
//! while carrying zero `LiveKit` or host-runtime dependencies.
//!
//! - Always works on [`sdk::OMachineClient`] (`default-features = false`).
//! - With the lightweight `ext-client` (or `host`) feature enabled, also works directly on
//!   [`sdk::ExtensionCallContext`] and [`sdk::ExtensionSignalContext`], automatically propagating
//!   `parent_call_id` and `parent_signal_id` for cross-extension cycle detection, cancellation
//!   cascades, deadline inheritance, and signal hop limits.

use proto::Value;
use proto::permissions::is_valid_control_namespace;
#[cfg(feature = "ext-client")]
use sdk::{ExtensionCallContext, ExtensionSignalContext};
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_DISPATCH_CREATE, CONTROL_DISPATCH_DELETE, CONTROL_DISPATCH_LIST, CONTROL_FLOOR_ACQUIRE,
    CONTROL_FLOOR_RELEASE, CONTROL_FLOOR_RENEW, CONTROL_PARTICIPANT_KICK, CONTROL_SESSION_CLOSE,
    CONTROL_SESSION_GET, CONTROL_SESSION_JOIN, CONTROL_SESSION_LEAVE, CONTROL_SESSION_LIST,
    CONTROL_SESSION_OPEN, CONTROL_SESSION_REFRESH_TOKEN, CONTROL_SESSION_SEND_DATA,
    CONTROL_SESSION_UPDATE, CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_TRACK_MUTE,
    REALTIME_CONTROL_NAMESPACE, RealtimeConfigTestReport, RealtimeDispatchCreateRequest,
    RealtimeDispatchCreateResponse, RealtimeDispatchDeleteRequest, RealtimeDispatchDeleteResponse,
    RealtimeDispatchListRequest, RealtimeDispatchListResponse, RealtimeFloorAcquireRequest,
    RealtimeFloorReleaseRequest, RealtimeFloorRenewRequest, RealtimeFloorResponse,
    RealtimeJoinOffer, RealtimeParticipantKickRequest, RealtimeParticipantKickResponse,
    RealtimeSessionCloseRequest, RealtimeSessionCloseResponse, RealtimeSessionGetRequest,
    RealtimeSessionGetResponse, RealtimeSessionJoinRequest, RealtimeSessionLeaveRequest,
    RealtimeSessionLeaveResponse, RealtimeSessionListRequest, RealtimeSessionListResponse,
    RealtimeSessionOpenRequest, RealtimeSessionOpenResponse, RealtimeSessionRefreshTokenRequest,
    RealtimeSessionSendDataRequest, RealtimeSessionSendDataResponse, RealtimeSessionUpdateRequest,
    RealtimeSessionUpdateResponse, RealtimeStatusReport, RealtimeTrackMuteRequest,
    RealtimeTrackMuteResponse,
};

mod sealed {
    pub trait Sealed {}
}

/// Sealed Control Plane transport implemented for [`OMachineClient`] and (under `ext-client`)
/// [`sdk::ExtensionCallContext`] and [`sdk::ExtensionSignalContext`].
#[allow(async_fn_in_trait)]
pub trait RealtimeControlTransport: sealed::Sealed {
    /// Invokes a Control Plane RPC `op` with JSON `payload`, preserving causal metadata when
    /// running inside an extension callback.
    async fn invoke_realtime_control(&self, op: &str, payload: Value) -> sdk::Result<Value>;
}

impl sealed::Sealed for OMachineClient {}

impl RealtimeControlTransport for OMachineClient {
    async fn invoke_realtime_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.control_ok(op, payload).await
    }
}

#[cfg(feature = "ext-client")]
impl sealed::Sealed for ExtensionCallContext {}

#[cfg(feature = "ext-client")]
impl RealtimeControlTransport for ExtensionCallContext {
    async fn invoke_realtime_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.call_control(op, payload).await
    }
}

#[cfg(feature = "ext-client")]
impl sealed::Sealed for ExtensionSignalContext {}

#[cfg(feature = "ext-client")]
impl RealtimeControlTransport for ExtensionSignalContext {
    async fn invoke_realtime_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.call_control(op, payload).await
    }
}

/// Borrowed typed Control Plane handle targeting an explicit realtime namespace (default
/// `"realtime"`, or any dynamically discovered namespace implementing `interface = "realtime"`).
#[derive(Debug, Clone)]
pub struct RealtimeControlHandle<'a, T: RealtimeControlTransport> {
    transport: &'a T,
    namespace: String,
}

impl<'a, T: RealtimeControlTransport> RealtimeControlHandle<'a, T> {
    /// Creates a typed handle targeting an explicit realtime Control Plane `namespace`, validating
    /// syntax and non-reservedness before issuing RPCs.
    pub fn new(transport: &'a T, namespace: impl Into<String>) -> sdk::Result<Self> {
        let raw = namespace.into();
        let trimmed = raw.trim();
        if !is_valid_control_namespace(trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid realtime control namespace '{raw}' (must be valid kebab-case and not reserved by the kernel)"
            )));
        }
        Ok(Self {
            transport,
            namespace: trimmed.to_owned(),
        })
    }

    /// Creates a typed handle targeting the default [`REALTIME_CONTROL_NAMESPACE`] (`"realtime"`).
    #[must_use]
    pub fn default_namespace(transport: &'a T) -> Self {
        Self {
            transport,
            namespace: REALTIME_CONTROL_NAMESPACE.to_owned(),
        }
    }

    /// Returns the Control Plane namespace targeted by this handle.
    #[inline]
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Fetches live provider health, config revision, session/join counts, and reconciler status (`"<ns>.status"`).
    pub async fn status(&self) -> sdk::Result<RealtimeStatusReport> {
        self.call_empty(CONTROL_STATUS).await
    }

    /// Probes SFU connectivity, credentials, and host-to-SFU clock skew (`"<ns>.test_config"`).
    pub async fn test_config(&self) -> sdk::Result<RealtimeConfigTestReport> {
        self.call_empty(CONTROL_TEST_CONFIG).await
    }

    /// Explicitly creates (or idempotently reuses via `resource_key`) a real-time SFU session (`"<ns>.session.open"`).
    pub async fn session_open(
        &self,
        req: &RealtimeSessionOpenRequest,
    ) -> sdk::Result<RealtimeSessionOpenResponse> {
        self.call_typed(CONTROL_SESSION_OPEN, req).await
    }

    /// Joins an active session with a multi-window composite identity (`"<ns>.session.join"`).
    pub async fn session_join(
        &self,
        req: &RealtimeSessionJoinRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        self.call_typed(CONTROL_SESSION_JOIN, req).await
    }

    /// Gracefully removes a caller-owned participant join and releases any held floor lease (`"<ns>.session.leave"`).
    pub async fn session_leave(
        &self,
        req: &RealtimeSessionLeaveRequest,
    ) -> sdk::Result<RealtimeSessionLeaveResponse> {
        self.call_typed(CONTROL_SESSION_LEAVE, req).await
    }

    /// Re-mints a short-lived JWT in place for an existing `participant_identity` (`"<ns>.session.refresh_token"`).
    pub async fn session_refresh_token(
        &self,
        req: &RealtimeSessionRefreshTokenRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        self.call_typed(CONTROL_SESSION_REFRESH_TOKEN, req).await
    }

    /// Lists real-time sessions matching optional filters with cursor pagination (`"<ns>.session.list"`).
    pub async fn session_list(
        &self,
        req: &RealtimeSessionListRequest,
    ) -> sdk::Result<RealtimeSessionListResponse> {
        self.call_typed(CONTROL_SESSION_LIST, req).await
    }

    /// Inspects one session record with optional live SFU participant/track snapshot (`"<ns>.session.get"`).
    pub async fn session_get(
        &self,
        req: &RealtimeSessionGetRequest,
    ) -> sdk::Result<RealtimeSessionGetResponse> {
        self.call_typed(CONTROL_SESSION_GET, req).await
    }

    /// Updates low-frequency session title, tracks, or metadata and mirrors to Room Metadata (`"<ns>.session.update"`).
    pub async fn session_update(
        &self,
        req: &RealtimeSessionUpdateRequest,
    ) -> sdk::Result<RealtimeSessionUpdateResponse> {
        self.call_typed(CONTROL_SESSION_UPDATE, req).await
    }

    /// Closes a session and deletes its SFU room idempotently (`"<ns>.session.close"`).
    pub async fn session_close(
        &self,
        req: &RealtimeSessionCloseRequest,
    ) -> sdk::Result<RealtimeSessionCloseResponse> {
        self.call_typed(CONTROL_SESSION_CLOSE, req).await
    }

    /// Injects a server-authoritative `DataChannel` message without a WebRTC client (`"<ns>.session.send_data"`).
    pub async fn session_send_data(
        &self,
        req: &RealtimeSessionSendDataRequest,
    ) -> sdk::Result<RealtimeSessionSendDataResponse> {
        self.call_typed(CONTROL_SESSION_SEND_DATA, req).await
    }

    /// Mutes or unmutes a published track without disconnecting the participant (`"<ns>.track.mute"`).
    pub async fn track_mute(
        &self,
        req: &RealtimeTrackMuteRequest,
    ) -> sdk::Result<RealtimeTrackMuteResponse> {
        self.call_typed(CONTROL_TRACK_MUTE, req).await
    }

    /// Evicts a participant or all joins of a `SourceId` with `revoke_token_ts` (`"<ns>.participant.kick"`).
    pub async fn participant_kick(
        &self,
        req: &RealtimeParticipantKickRequest,
    ) -> sdk::Result<RealtimeParticipantKickResponse> {
        self.call_typed(CONTROL_PARTICIPANT_KICK, req).await
    }

    /// Atomically acquires exclusive Floor Control via CAS (`"<ns>.floor.acquire"`).
    pub async fn floor_acquire(
        &self,
        req: &RealtimeFloorAcquireRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        self.call_typed(CONTROL_FLOOR_ACQUIRE, req).await
    }

    /// Extends TTL of an active Floor Control lease matching `lease_epoch` (`"<ns>.floor.renew"`).
    pub async fn floor_renew(
        &self,
        req: &RealtimeFloorRenewRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        self.call_typed(CONTROL_FLOOR_RENEW, req).await
    }

    /// Releases Floor Control back to the session default owner (`"<ns>.floor.release"`).
    pub async fn floor_release(
        &self,
        req: &RealtimeFloorReleaseRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        self.call_typed(CONTROL_FLOOR_RELEASE, req).await
    }

    /// Dispatches an external `livekit-agents` worker into the session room (`"<ns>.dispatch.create"`).
    pub async fn dispatch_create(
        &self,
        req: &RealtimeDispatchCreateRequest,
    ) -> sdk::Result<RealtimeDispatchCreateResponse> {
        self.call_typed(CONTROL_DISPATCH_CREATE, req).await
    }

    /// Lists active `livekit-agents` dispatches on the session room (`"<ns>.dispatch.list"`).
    pub async fn dispatch_list(
        &self,
        req: &RealtimeDispatchListRequest,
    ) -> sdk::Result<RealtimeDispatchListResponse> {
        self.call_typed(CONTROL_DISPATCH_LIST, req).await
    }

    /// Deletes an active `livekit-agents` dispatch from the session room (`"<ns>.dispatch.delete"`).
    pub async fn dispatch_delete(
        &self,
        req: &RealtimeDispatchDeleteRequest,
    ) -> sdk::Result<RealtimeDispatchDeleteResponse> {
        self.call_typed(CONTROL_DISPATCH_DELETE, req).await
    }

    async fn call_empty<Resp: DeserializeOwned>(&self, action: &str) -> sdk::Result<Resp> {
        self.call_raw(action, json!({})).await
    }

    async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        action: &str,
        req: &Req,
    ) -> sdk::Result<Resp> {
        let payload = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!(
                "serialize '{}.{action}' request failed: {err}",
                self.namespace
            ))
        })?;
        self.call_raw(action, payload).await
    }

    async fn call_raw<Resp: DeserializeOwned>(
        &self,
        action: &str,
        payload: Value,
    ) -> sdk::Result<Resp> {
        let op = format!("{}.{action}", self.namespace);
        let value = self.transport.invoke_realtime_control(&op, payload).await?;
        serde_json::from_value(value)
            .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
    }
}

/// Typed default-namespace (`"realtime.*"`) Control Plane operations automatically implemented for
/// [`OMachineClient`] and (under `ext-client` / `host`) [`sdk::ExtensionCallContext`] and
/// [`sdk::ExtensionSignalContext`].
#[allow(async_fn_in_trait)]
pub trait RealtimeControlClient {
    /// Fetches live provider health, config revision, session/join counts, and reconciler status (`"realtime.status"`).
    async fn realtime_status(&self) -> sdk::Result<RealtimeStatusReport>;

    /// Probes SFU connectivity, credentials, and host-to-SFU clock skew (`"realtime.test_config"`).
    async fn realtime_test_config(&self) -> sdk::Result<RealtimeConfigTestReport>;

    /// Explicitly creates (or idempotently reuses via `resource_key`) a real-time SFU session (`"realtime.session.open"`).
    async fn realtime_session_open(
        &self,
        req: &RealtimeSessionOpenRequest,
    ) -> sdk::Result<RealtimeSessionOpenResponse>;

    /// Joins an active session with a multi-window composite identity (`"realtime.session.join"`).
    async fn realtime_session_join(
        &self,
        req: &RealtimeSessionJoinRequest,
    ) -> sdk::Result<RealtimeJoinOffer>;

    /// Gracefully removes a caller-owned participant join and releases any held floor lease (`"realtime.session.leave"`).
    async fn realtime_session_leave(
        &self,
        req: &RealtimeSessionLeaveRequest,
    ) -> sdk::Result<RealtimeSessionLeaveResponse>;

    /// Re-mints a short-lived JWT in place for an existing `participant_identity` (`"realtime.session.refresh_token"`).
    async fn realtime_session_refresh_token(
        &self,
        req: &RealtimeSessionRefreshTokenRequest,
    ) -> sdk::Result<RealtimeJoinOffer>;

    /// Lists real-time sessions matching optional filters with cursor pagination (`"realtime.session.list"`).
    async fn realtime_session_list(
        &self,
        req: &RealtimeSessionListRequest,
    ) -> sdk::Result<RealtimeSessionListResponse>;

    /// Inspects one session record with optional live SFU participant/track snapshot (`"realtime.session.get"`).
    async fn realtime_session_get(
        &self,
        req: &RealtimeSessionGetRequest,
    ) -> sdk::Result<RealtimeSessionGetResponse>;

    /// Updates low-frequency session title, tracks, or metadata and mirrors to Room Metadata (`"realtime.session.update"`).
    async fn realtime_session_update(
        &self,
        req: &RealtimeSessionUpdateRequest,
    ) -> sdk::Result<RealtimeSessionUpdateResponse>;

    /// Closes a session and deletes its SFU room idempotently (`"realtime.session.close"`).
    async fn realtime_session_close(
        &self,
        req: &RealtimeSessionCloseRequest,
    ) -> sdk::Result<RealtimeSessionCloseResponse>;

    /// Injects a server-authoritative `DataChannel` message without a WebRTC client (`"realtime.session.send_data"`).
    async fn realtime_session_send_data(
        &self,
        req: &RealtimeSessionSendDataRequest,
    ) -> sdk::Result<RealtimeSessionSendDataResponse>;

    /// Mutes or unmutes a published track without disconnecting the participant (`"realtime.track.mute"`).
    async fn realtime_track_mute(
        &self,
        req: &RealtimeTrackMuteRequest,
    ) -> sdk::Result<RealtimeTrackMuteResponse>;

    /// Evicts a participant or all joins of a `SourceId` with `revoke_token_ts` (`"realtime.participant.kick"`).
    async fn realtime_participant_kick(
        &self,
        req: &RealtimeParticipantKickRequest,
    ) -> sdk::Result<RealtimeParticipantKickResponse>;

    /// Atomically acquires exclusive Floor Control via CAS (`"realtime.floor.acquire"`).
    async fn realtime_floor_acquire(
        &self,
        req: &RealtimeFloorAcquireRequest,
    ) -> sdk::Result<RealtimeFloorResponse>;

    /// Extends TTL of an active Floor Control lease matching `lease_epoch` (`"realtime.floor.renew"`).
    async fn realtime_floor_renew(
        &self,
        req: &RealtimeFloorRenewRequest,
    ) -> sdk::Result<RealtimeFloorResponse>;

    /// Releases Floor Control back to the session default owner (`"realtime.floor.release"`).
    async fn realtime_floor_release(
        &self,
        req: &RealtimeFloorReleaseRequest,
    ) -> sdk::Result<RealtimeFloorResponse>;

    /// Dispatches an external `livekit-agents` worker into the session room (`"realtime.dispatch.create"`).
    async fn realtime_dispatch_create(
        &self,
        req: &RealtimeDispatchCreateRequest,
    ) -> sdk::Result<RealtimeDispatchCreateResponse>;

    /// Lists active `livekit-agents` dispatches on the session room (`"realtime.dispatch.list"`).
    async fn realtime_dispatch_list(
        &self,
        req: &RealtimeDispatchListRequest,
    ) -> sdk::Result<RealtimeDispatchListResponse>;

    /// Deletes an active `livekit-agents` dispatch from the session room (`"realtime.dispatch.delete"`).
    async fn realtime_dispatch_delete(
        &self,
        req: &RealtimeDispatchDeleteRequest,
    ) -> sdk::Result<RealtimeDispatchDeleteResponse>;
}

impl<T: RealtimeControlTransport> RealtimeControlClient for T {
    async fn realtime_status(&self) -> sdk::Result<RealtimeStatusReport> {
        RealtimeControlHandle::default_namespace(self)
            .status()
            .await
    }

    async fn realtime_test_config(&self) -> sdk::Result<RealtimeConfigTestReport> {
        RealtimeControlHandle::default_namespace(self)
            .test_config()
            .await
    }

    async fn realtime_session_open(
        &self,
        req: &RealtimeSessionOpenRequest,
    ) -> sdk::Result<RealtimeSessionOpenResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_open(req)
            .await
    }

    async fn realtime_session_join(
        &self,
        req: &RealtimeSessionJoinRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        RealtimeControlHandle::default_namespace(self)
            .session_join(req)
            .await
    }

    async fn realtime_session_leave(
        &self,
        req: &RealtimeSessionLeaveRequest,
    ) -> sdk::Result<RealtimeSessionLeaveResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_leave(req)
            .await
    }

    async fn realtime_session_refresh_token(
        &self,
        req: &RealtimeSessionRefreshTokenRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        RealtimeControlHandle::default_namespace(self)
            .session_refresh_token(req)
            .await
    }

    async fn realtime_session_list(
        &self,
        req: &RealtimeSessionListRequest,
    ) -> sdk::Result<RealtimeSessionListResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_list(req)
            .await
    }

    async fn realtime_session_get(
        &self,
        req: &RealtimeSessionGetRequest,
    ) -> sdk::Result<RealtimeSessionGetResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_get(req)
            .await
    }

    async fn realtime_session_update(
        &self,
        req: &RealtimeSessionUpdateRequest,
    ) -> sdk::Result<RealtimeSessionUpdateResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_update(req)
            .await
    }

    async fn realtime_session_close(
        &self,
        req: &RealtimeSessionCloseRequest,
    ) -> sdk::Result<RealtimeSessionCloseResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_close(req)
            .await
    }

    async fn realtime_session_send_data(
        &self,
        req: &RealtimeSessionSendDataRequest,
    ) -> sdk::Result<RealtimeSessionSendDataResponse> {
        RealtimeControlHandle::default_namespace(self)
            .session_send_data(req)
            .await
    }

    async fn realtime_track_mute(
        &self,
        req: &RealtimeTrackMuteRequest,
    ) -> sdk::Result<RealtimeTrackMuteResponse> {
        RealtimeControlHandle::default_namespace(self)
            .track_mute(req)
            .await
    }

    async fn realtime_participant_kick(
        &self,
        req: &RealtimeParticipantKickRequest,
    ) -> sdk::Result<RealtimeParticipantKickResponse> {
        RealtimeControlHandle::default_namespace(self)
            .participant_kick(req)
            .await
    }

    async fn realtime_floor_acquire(
        &self,
        req: &RealtimeFloorAcquireRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        RealtimeControlHandle::default_namespace(self)
            .floor_acquire(req)
            .await
    }

    async fn realtime_floor_renew(
        &self,
        req: &RealtimeFloorRenewRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        RealtimeControlHandle::default_namespace(self)
            .floor_renew(req)
            .await
    }

    async fn realtime_floor_release(
        &self,
        req: &RealtimeFloorReleaseRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        RealtimeControlHandle::default_namespace(self)
            .floor_release(req)
            .await
    }

    async fn realtime_dispatch_create(
        &self,
        req: &RealtimeDispatchCreateRequest,
    ) -> sdk::Result<RealtimeDispatchCreateResponse> {
        RealtimeControlHandle::default_namespace(self)
            .dispatch_create(req)
            .await
    }

    async fn realtime_dispatch_list(
        &self,
        req: &RealtimeDispatchListRequest,
    ) -> sdk::Result<RealtimeDispatchListResponse> {
        RealtimeControlHandle::default_namespace(self)
            .dispatch_list(req)
            .await
    }

    async fn realtime_dispatch_delete(
        &self,
        req: &RealtimeDispatchDeleteRequest,
    ) -> sdk::Result<RealtimeDispatchDeleteResponse> {
        RealtimeControlHandle::default_namespace(self)
            .dispatch_delete(req)
            .await
    }
}
