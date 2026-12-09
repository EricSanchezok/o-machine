// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `embodied.*` Control Plane extension trait ([`EmbodiedControlClient`]) mounted
//! on [`sdk::OMachineClient`], sharing exact [`crate::contract`] DTOs with `oms-ext-embodied`.

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    BodyBindCerebellumRequest, BodyIdRequest, BodyListResponse, BodySafetyLockRequest, BodySummary,
    BodyTokenCreateResponse, BodyUpsertRequest, CONTROL_BODY_BIND_CEREBELLUM, CONTROL_BODY_GET,
    CONTROL_BODY_LIST, CONTROL_BODY_LOCK, CONTROL_BODY_REMOVE, CONTROL_BODY_TOKEN_CREATE,
    CONTROL_BODY_TOKEN_REVOKE, CONTROL_BODY_UNLOCK, CONTROL_BODY_UPSERT, CONTROL_CEREBELLUM_GET,
    CONTROL_CEREBELLUM_LIST, CONTROL_CEREBELLUM_REMOVE, CONTROL_CEREBELLUM_TEST,
    CONTROL_CEREBELLUM_UPSERT, CONTROL_SESSION_DETACH, CONTROL_SESSION_EMERGENCY_STOP,
    CONTROL_SESSION_INSPECT, CONTROL_SESSION_LIST, CONTROL_SESSION_TRACE, CONTROL_STATUS,
    CONTROL_TEST_CONFIG, CerebellumIdRequest, CerebellumListResponse, CerebellumSummary,
    CerebellumTestReport, CerebellumUpsertRequest, EMBODIED_CONTROL_NAMESPACE,
    EmbodiedConfigTestReport, EmbodiedStatusReport, RemoveResponse, SessionEmergencyStopRequest,
    SessionEmergencyStopResponse, SessionListResponse, SessionSnapshot, SessionTraceRequest,
    SessionTraceResponse,
};

/// Typed `embodied.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait EmbodiedControlClient {
    /// Inspects embodied runtime health, listener bind address, and registry counts (`"embodied.status"`).
    async fn embodied_status(&self) -> sdk::Result<EmbodiedStatusReport>;

    /// Validates current declarative configuration (`"embodied.test_config"`).
    async fn embodied_test_config(&self) -> sdk::Result<EmbodiedConfigTestReport>;

    /// Lists all registered remote Cerebellums and mode defaults (`"embodied.cerebellum.list"`).
    async fn embodied_cerebellum_list(&self) -> sdk::Result<CerebellumListResponse>;

    /// Inspects one registered remote Cerebellum (`"embodied.cerebellum.get"`).
    async fn embodied_cerebellum_get(&self, id: &str) -> sdk::Result<CerebellumSummary>;

    /// Registers or updates a remote Cerebellum (`"embodied.cerebellum.upsert"`).
    async fn embodied_cerebellum_upsert(
        &self,
        req: &CerebellumUpsertRequest,
    ) -> sdk::Result<CerebellumSummary>;

    /// Removes a remote Cerebellum (`"embodied.cerebellum.remove"`).
    async fn embodied_cerebellum_remove(&self, id: &str) -> sdk::Result<RemoveResponse>;

    /// Probes connectivity and latency of a remote Cerebellum (`"embodied.cerebellum.test"`).
    async fn embodied_cerebellum_test(&self, id: &str) -> sdk::Result<CerebellumTestReport>;

    /// Lists all registered Bodies with live status and session state (`"embodied.body.list"`).
    async fn embodied_body_list(&self) -> sdk::Result<BodyListResponse>;

    /// Inspects one Body by `body_id` (`"embodied.body.get"`).
    async fn embodied_body_get(&self, body_id: &str) -> sdk::Result<BodySummary>;

    /// Registers or updates an external Body Adapter (`"embodied.body.upsert"`).
    async fn embodied_body_upsert(&self, req: &BodyUpsertRequest) -> sdk::Result<BodySummary>;

    /// Removes a Body and revokes its token (`"embodied.body.remove"`).
    async fn embodied_body_remove(&self, body_id: &str) -> sdk::Result<RemoveResponse>;

    /// Binds a Body to a remote Cerebellum (`None` = Brain-only mode) (`"embodied.body.bind_cerebellum"`).
    async fn embodied_body_bind_cerebellum(
        &self,
        req: &BodyBindCerebellumRequest,
    ) -> sdk::Result<BodySummary>;

    /// Mints a fresh Reverse-WS Bearer token for a Body (`"embodied.body.token_create"`).
    async fn embodied_body_token_create(
        &self,
        body_id: &str,
    ) -> sdk::Result<BodyTokenCreateResponse>;

    /// Revokes a Body's Reverse-WS Bearer token (`"embodied.body.token_revoke"`).
    async fn embodied_body_token_revoke(&self, body_id: &str) -> sdk::Result<RemoveResponse>;

    /// Explicitly unlocks a Body's safety lock (`"embodied.body.unlock"`).
    async fn embodied_body_unlock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot>;

    /// Explicitly locks a Body's safety lock (`"embodied.body.lock"`).
    async fn embodied_body_lock(&self, req: &BodySafetyLockRequest)
    -> sdk::Result<SessionSnapshot>;

    /// Lists all active Body sessions (`"embodied.session.list"`).
    async fn embodied_session_list(&self) -> sdk::Result<SessionListResponse>;

    /// Inspects one Body session (`"embodied.session.inspect"`).
    async fn embodied_session_inspect(&self, body_id: &str) -> sdk::Result<SessionSnapshot>;

    /// Exports recent black-box ticks from `SessionRecorder` (`"embodied.session.trace"`).
    async fn embodied_session_trace(
        &self,
        req: &SessionTraceRequest,
    ) -> sdk::Result<SessionTraceResponse>;

    /// Forcefully detaches a Body session from its bound Bot (`"embodied.session.detach"`).
    async fn embodied_session_detach(&self, body_id: &str) -> sdk::Result<SessionSnapshot>;

    /// Triggers operator kill-switch on one or all Bodies (`"embodied.session.emergency_stop"`).
    async fn embodied_session_emergency_stop(
        &self,
        req: &SessionEmergencyStopRequest,
    ) -> sdk::Result<SessionEmergencyStopResponse>;
}

impl EmbodiedControlClient for OMachineClient {
    async fn embodied_status(&self) -> sdk::Result<EmbodiedStatusReport> {
        call_empty(self, CONTROL_STATUS).await
    }

    async fn embodied_test_config(&self) -> sdk::Result<EmbodiedConfigTestReport> {
        call_empty(self, CONTROL_TEST_CONFIG).await
    }

    async fn embodied_cerebellum_list(&self) -> sdk::Result<CerebellumListResponse> {
        call_empty(self, CONTROL_CEREBELLUM_LIST).await
    }

    async fn embodied_cerebellum_get(&self, id: &str) -> sdk::Result<CerebellumSummary> {
        call_typed(
            self,
            CONTROL_CEREBELLUM_GET,
            &CerebellumIdRequest { id: id.to_owned() },
        )
        .await
    }

    async fn embodied_cerebellum_upsert(
        &self,
        req: &CerebellumUpsertRequest,
    ) -> sdk::Result<CerebellumSummary> {
        call_typed(self, CONTROL_CEREBELLUM_UPSERT, req).await
    }

    async fn embodied_cerebellum_remove(&self, id: &str) -> sdk::Result<RemoveResponse> {
        call_typed(
            self,
            CONTROL_CEREBELLUM_REMOVE,
            &CerebellumIdRequest { id: id.to_owned() },
        )
        .await
    }

    async fn embodied_cerebellum_test(&self, id: &str) -> sdk::Result<CerebellumTestReport> {
        call_typed(
            self,
            CONTROL_CEREBELLUM_TEST,
            &CerebellumIdRequest { id: id.to_owned() },
        )
        .await
    }

    async fn embodied_body_list(&self) -> sdk::Result<BodyListResponse> {
        call_empty(self, CONTROL_BODY_LIST).await
    }

    async fn embodied_body_get(&self, body_id: &str) -> sdk::Result<BodySummary> {
        call_typed(
            self,
            CONTROL_BODY_GET,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_body_upsert(&self, req: &BodyUpsertRequest) -> sdk::Result<BodySummary> {
        call_typed(self, CONTROL_BODY_UPSERT, req).await
    }

    async fn embodied_body_remove(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        call_typed(
            self,
            CONTROL_BODY_REMOVE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_body_bind_cerebellum(
        &self,
        req: &BodyBindCerebellumRequest,
    ) -> sdk::Result<BodySummary> {
        call_typed(self, CONTROL_BODY_BIND_CEREBELLUM, req).await
    }

    async fn embodied_body_token_create(
        &self,
        body_id: &str,
    ) -> sdk::Result<BodyTokenCreateResponse> {
        call_typed(
            self,
            CONTROL_BODY_TOKEN_CREATE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_body_token_revoke(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        call_typed(
            self,
            CONTROL_BODY_TOKEN_REVOKE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_body_unlock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot> {
        call_typed(self, CONTROL_BODY_UNLOCK, req).await
    }

    async fn embodied_body_lock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot> {
        call_typed(self, CONTROL_BODY_LOCK, req).await
    }

    async fn embodied_session_list(&self) -> sdk::Result<SessionListResponse> {
        call_empty(self, CONTROL_SESSION_LIST).await
    }

    async fn embodied_session_inspect(&self, body_id: &str) -> sdk::Result<SessionSnapshot> {
        call_typed(
            self,
            CONTROL_SESSION_INSPECT,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_session_trace(
        &self,
        req: &SessionTraceRequest,
    ) -> sdk::Result<SessionTraceResponse> {
        call_typed(self, CONTROL_SESSION_TRACE, req).await
    }

    async fn embodied_session_detach(&self, body_id: &str) -> sdk::Result<SessionSnapshot> {
        call_typed(
            self,
            CONTROL_SESSION_DETACH,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    async fn embodied_session_emergency_stop(
        &self,
        req: &SessionEmergencyStopRequest,
    ) -> sdk::Result<SessionEmergencyStopResponse> {
        call_typed(self, CONTROL_SESSION_EMERGENCY_STOP, req).await
    }
}

async fn call_empty<Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
) -> sdk::Result<Resp> {
    let op = format!("{EMBODIED_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, json!({})).await?;
    decode_value(&op, payload)
}

async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Resp> {
    let op = format!("{EMBODIED_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    let payload = client.control_ok(&op, body).await?;
    decode_value(&op, payload)
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
