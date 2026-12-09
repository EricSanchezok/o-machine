// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `realtime.*` Control Plane extension trait for [`sdk::OMachineClient`], sharing
//! exact [`crate::contract`] DTOs with [`crate::RealtimeManager`] while carrying zero `LiveKit` or
//! host-runtime dependencies.

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_DISPATCH_CREATE, CONTROL_DISPATCH_DELETE, CONTROL_DISPATCH_LIST, CONTROL_FLOOR_ACQUIRE,
    CONTROL_FLOOR_RELEASE, CONTROL_FLOOR_RENEW, CONTROL_PARTICIPANT_KICK, CONTROL_SESSION_CLOSE,
    CONTROL_SESSION_GET, CONTROL_SESSION_JOIN, CONTROL_SESSION_LIST, CONTROL_SESSION_OPEN,
    CONTROL_SESSION_REFRESH_TOKEN, CONTROL_SESSION_SEND_DATA, CONTROL_SESSION_UPDATE,
    CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_TRACK_MUTE, REALTIME_CONTROL_NAMESPACE,
    RealtimeConfigTestReport, RealtimeDispatchCreateRequest, RealtimeDispatchCreateResponse,
    RealtimeDispatchDeleteRequest, RealtimeDispatchDeleteResponse, RealtimeDispatchListRequest,
    RealtimeDispatchListResponse, RealtimeFloorAcquireRequest, RealtimeFloorReleaseRequest,
    RealtimeFloorRenewRequest, RealtimeFloorResponse, RealtimeJoinOffer,
    RealtimeParticipantKickRequest, RealtimeParticipantKickResponse, RealtimeSessionCloseRequest,
    RealtimeSessionCloseResponse, RealtimeSessionGetRequest, RealtimeSessionGetResponse,
    RealtimeSessionJoinRequest, RealtimeSessionListRequest, RealtimeSessionListResponse,
    RealtimeSessionOpenRequest, RealtimeSessionOpenResponse, RealtimeSessionRefreshTokenRequest,
    RealtimeSessionSendDataRequest, RealtimeSessionSendDataResponse, RealtimeSessionUpdateRequest,
    RealtimeSessionUpdateResponse, RealtimeStatusReport, RealtimeTrackMuteRequest,
    RealtimeTrackMuteResponse,
};

/// Typed `realtime.*` Control Plane operations mounted on [`OMachineClient`].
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

    /// Re-mints a short-lived JWT in place for an existing `participant_identity` (`"realtime.session.refresh_token"`).
    async fn realtime_session_refresh_token(
        &self,
        req: &RealtimeSessionRefreshTokenRequest,
    ) -> sdk::Result<RealtimeJoinOffer>;

    /// Lists real-time sessions matching optional filters (`"realtime.session.list"`).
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

impl RealtimeControlClient for OMachineClient {
    async fn realtime_status(&self) -> sdk::Result<RealtimeStatusReport> {
        call_empty(self, CONTROL_STATUS).await
    }

    async fn realtime_test_config(&self) -> sdk::Result<RealtimeConfigTestReport> {
        call_empty(self, CONTROL_TEST_CONFIG).await
    }

    async fn realtime_session_open(
        &self,
        req: &RealtimeSessionOpenRequest,
    ) -> sdk::Result<RealtimeSessionOpenResponse> {
        call_typed(self, CONTROL_SESSION_OPEN, req).await
    }

    async fn realtime_session_join(
        &self,
        req: &RealtimeSessionJoinRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        call_typed(self, CONTROL_SESSION_JOIN, req).await
    }

    async fn realtime_session_refresh_token(
        &self,
        req: &RealtimeSessionRefreshTokenRequest,
    ) -> sdk::Result<RealtimeJoinOffer> {
        call_typed(self, CONTROL_SESSION_REFRESH_TOKEN, req).await
    }

    async fn realtime_session_list(
        &self,
        req: &RealtimeSessionListRequest,
    ) -> sdk::Result<RealtimeSessionListResponse> {
        call_typed(self, CONTROL_SESSION_LIST, req).await
    }

    async fn realtime_session_get(
        &self,
        req: &RealtimeSessionGetRequest,
    ) -> sdk::Result<RealtimeSessionGetResponse> {
        call_typed(self, CONTROL_SESSION_GET, req).await
    }

    async fn realtime_session_update(
        &self,
        req: &RealtimeSessionUpdateRequest,
    ) -> sdk::Result<RealtimeSessionUpdateResponse> {
        call_typed(self, CONTROL_SESSION_UPDATE, req).await
    }

    async fn realtime_session_close(
        &self,
        req: &RealtimeSessionCloseRequest,
    ) -> sdk::Result<RealtimeSessionCloseResponse> {
        call_typed(self, CONTROL_SESSION_CLOSE, req).await
    }

    async fn realtime_session_send_data(
        &self,
        req: &RealtimeSessionSendDataRequest,
    ) -> sdk::Result<RealtimeSessionSendDataResponse> {
        call_typed(self, CONTROL_SESSION_SEND_DATA, req).await
    }

    async fn realtime_track_mute(
        &self,
        req: &RealtimeTrackMuteRequest,
    ) -> sdk::Result<RealtimeTrackMuteResponse> {
        call_typed(self, CONTROL_TRACK_MUTE, req).await
    }

    async fn realtime_participant_kick(
        &self,
        req: &RealtimeParticipantKickRequest,
    ) -> sdk::Result<RealtimeParticipantKickResponse> {
        call_typed(self, CONTROL_PARTICIPANT_KICK, req).await
    }

    async fn realtime_floor_acquire(
        &self,
        req: &RealtimeFloorAcquireRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        call_typed(self, CONTROL_FLOOR_ACQUIRE, req).await
    }

    async fn realtime_floor_renew(
        &self,
        req: &RealtimeFloorRenewRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        call_typed(self, CONTROL_FLOOR_RENEW, req).await
    }

    async fn realtime_floor_release(
        &self,
        req: &RealtimeFloorReleaseRequest,
    ) -> sdk::Result<RealtimeFloorResponse> {
        call_typed(self, CONTROL_FLOOR_RELEASE, req).await
    }

    async fn realtime_dispatch_create(
        &self,
        req: &RealtimeDispatchCreateRequest,
    ) -> sdk::Result<RealtimeDispatchCreateResponse> {
        call_typed(self, CONTROL_DISPATCH_CREATE, req).await
    }

    async fn realtime_dispatch_list(
        &self,
        req: &RealtimeDispatchListRequest,
    ) -> sdk::Result<RealtimeDispatchListResponse> {
        call_typed(self, CONTROL_DISPATCH_LIST, req).await
    }

    async fn realtime_dispatch_delete(
        &self,
        req: &RealtimeDispatchDeleteRequest,
    ) -> sdk::Result<RealtimeDispatchDeleteResponse> {
        call_typed(self, CONTROL_DISPATCH_DELETE, req).await
    }
}

async fn call_empty<Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
) -> sdk::Result<Resp> {
    let op = format!("{REALTIME_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, json!({})).await?;
    decode_value(&op, payload)
}

async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Resp> {
    let op = format!("{REALTIME_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    let payload = client.control_ok(&op, body).await?;
    decode_value(&op, payload)
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
