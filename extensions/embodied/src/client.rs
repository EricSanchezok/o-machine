// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `<namespace>.*` Control Plane client ([`EmbodiedControlClient`] and
//! [`EmbodiedControlHandle`]) sharing exact [`crate::contract`] DTOs with `oms-ext-embodied`
//! while carrying zero host-runtime or CLI dependencies.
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
    BodyBindCerebellumRequest, BodyIdRequest, BodyListRequest, BodyListResponse, BodyPatchRequest,
    BodySafetyLockRequest, BodySenseRpcRequest, BodySenseRpcResponse, BodySetEnabledRequest,
    BodySummary, BodyTokenCreateResponse, BodyUpsertRequest, CONTROL_BODY_BIND_CEREBELLUM,
    CONTROL_BODY_GET, CONTROL_BODY_LIST, CONTROL_BODY_LOCK, CONTROL_BODY_PATCH,
    CONTROL_BODY_REMOVE, CONTROL_BODY_SENSE, CONTROL_BODY_SET_ENABLED, CONTROL_BODY_TOKEN_CREATE,
    CONTROL_BODY_TOKEN_REVOKE, CONTROL_BODY_UNLOCK, CONTROL_BODY_UPSERT,
    CONTROL_CEREBELLUM_CATALOG, CONTROL_CEREBELLUM_DISCOVER_MODELS, CONTROL_CEREBELLUM_GET,
    CONTROL_CEREBELLUM_LIST, CONTROL_CEREBELLUM_PATCH, CONTROL_CEREBELLUM_REMOVE,
    CONTROL_CEREBELLUM_TEST, CONTROL_CEREBELLUM_UPSERT, CONTROL_SESSION_DETACH,
    CONTROL_SESSION_EMERGENCY_STOP, CONTROL_SESSION_INSPECT, CONTROL_SESSION_LIST,
    CONTROL_SESSION_TRACE, CONTROL_STATUS, CONTROL_TEST_CONFIG, CerebellumCatalogResponse,
    CerebellumDiscoverModelsRequest, CerebellumDiscoverModelsResponse, CerebellumDraftSpec,
    CerebellumIdRequest, CerebellumListRequest, CerebellumListResponse, CerebellumPatchRequest,
    CerebellumSummary, CerebellumTestReport, CerebellumTestRequest, CerebellumUpsertRequest,
    EMBODIED_CONTROL_NAMESPACE, EmbodiedConfigTestReport, EmbodiedStatusReport, RemoveResponse,
    SessionDetachRequest, SessionEmergencyStopRequest, SessionEmergencyStopResponse,
    SessionListRequest, SessionListResponse, SessionSnapshot, SessionTraceRequest,
    SessionTraceResponse,
};

mod sealed {
    pub trait Sealed {}
}

/// Sealed Control Plane transport implemented for [`OMachineClient`] and (under `ext-client`)
/// [`sdk::ExtensionCallContext`] and [`sdk::ExtensionSignalContext`].
#[allow(async_fn_in_trait)]
pub trait EmbodiedControlTransport: sealed::Sealed {
    /// Invokes a Control Plane RPC `op` with JSON `payload`, preserving causal metadata when
    /// running inside an extension callback.
    async fn invoke_embodied_control(&self, op: &str, payload: Value) -> sdk::Result<Value>;
}

impl sealed::Sealed for OMachineClient {}

impl EmbodiedControlTransport for OMachineClient {
    async fn invoke_embodied_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.control_ok(op, payload).await
    }
}

#[cfg(feature = "ext-client")]
impl sealed::Sealed for ExtensionCallContext {}

#[cfg(feature = "ext-client")]
impl EmbodiedControlTransport for ExtensionCallContext {
    async fn invoke_embodied_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.call_control(op, payload).await
    }
}

#[cfg(feature = "ext-client")]
impl sealed::Sealed for ExtensionSignalContext {}

#[cfg(feature = "ext-client")]
impl EmbodiedControlTransport for ExtensionSignalContext {
    async fn invoke_embodied_control(&self, op: &str, payload: Value) -> sdk::Result<Value> {
        self.call_control(op, payload).await
    }
}

/// Borrowed typed Control Plane handle targeting an explicit embodied namespace (default
/// `"embodied"`, or any dynamically discovered node namespace implementing `interface = "embodied"`,
/// e.g. `"embodied-lab"`).
#[derive(Debug, Clone)]
pub struct EmbodiedControlHandle<'a, T: EmbodiedControlTransport> {
    transport: &'a T,
    namespace: String,
}

impl<'a, T: EmbodiedControlTransport> EmbodiedControlHandle<'a, T> {
    /// Creates a typed handle targeting an explicit embodied Control Plane `namespace`, validating
    /// syntax and non-reservedness before issuing RPCs.
    pub fn new(transport: &'a T, namespace: impl Into<String>) -> sdk::Result<Self> {
        let raw = namespace.into();
        let trimmed = raw.trim();
        if !is_valid_control_namespace(trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid embodied control namespace '{raw}' (must be valid kebab-case and not reserved by the kernel)"
            )));
        }
        Ok(Self {
            transport,
            namespace: trimmed.to_owned(),
        })
    }

    /// Creates a typed handle targeting the default [`EMBODIED_CONTROL_NAMESPACE`] (`"embodied"`).
    #[must_use]
    pub fn default_namespace(transport: &'a T) -> Self {
        Self {
            transport,
            namespace: EMBODIED_CONTROL_NAMESPACE.to_owned(),
        }
    }

    /// Returns the Control Plane namespace targeted by this handle.
    #[inline]
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    async fn call_empty<Resp: DeserializeOwned>(&self, action: &str) -> sdk::Result<Resp> {
        let op = format!("{}.{action}", self.namespace);
        let payload = self
            .transport
            .invoke_embodied_control(&op, json!({}))
            .await?;
        decode_value(&op, payload)
    }

    async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        action: &str,
        req: &Req,
    ) -> sdk::Result<Resp> {
        let op = format!("{}.{action}", self.namespace);
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        let payload = self.transport.invoke_embodied_control(&op, body).await?;
        decode_value(&op, payload)
    }

    /// Inspects embodied runtime health, namespace, config revision, listener, and counts (`"<ns>.status"`).
    pub async fn status(&self) -> sdk::Result<EmbodiedStatusReport> {
        self.call_empty(CONTROL_STATUS).await
    }

    /// Validates declarative configuration and runs readiness checks (`"<ns>.test_config"`).
    pub async fn test_config(&self) -> sdk::Result<EmbodiedConfigTestReport> {
        self.call_empty(CONTROL_TEST_CONFIG).await
    }

    /// Returns built-in Cerebellum protocol descriptors and recommended models (`"<ns>.cerebellum.catalog"`).
    pub async fn cerebellum_catalog(&self) -> sdk::Result<CerebellumCatalogResponse> {
        self.call_empty(CONTROL_CEREBELLUM_CATALOG).await
    }

    /// Discovers live decision models from a supported multi-model gateway (`"<ns>.cerebellum.discover_models"`).
    pub async fn cerebellum_discover_models(
        &self,
        req: &CerebellumDiscoverModelsRequest,
    ) -> sdk::Result<CerebellumDiscoverModelsResponse> {
        self.call_typed(CONTROL_CEREBELLUM_DISCOVER_MODELS, req)
            .await
    }

    /// Lists registered remote Cerebellums and mode defaults (`"<ns>.cerebellum.list"`).
    pub async fn cerebellum_list(
        &self,
        req: &CerebellumListRequest,
    ) -> sdk::Result<CerebellumListResponse> {
        self.call_typed(CONTROL_CEREBELLUM_LIST, req).await
    }

    /// Inspects one registered remote Cerebellum (`"<ns>.cerebellum.get"`).
    pub async fn cerebellum_get(&self, id: &str) -> sdk::Result<CerebellumSummary> {
        self.call_typed(
            CONTROL_CEREBELLUM_GET,
            &CerebellumIdRequest { id: id.to_owned() },
        )
        .await
    }

    /// Registers or replaces a remote Cerebellum (`"<ns>.cerebellum.upsert"`).
    pub async fn cerebellum_upsert(
        &self,
        req: &CerebellumUpsertRequest,
    ) -> sdk::Result<CerebellumSummary> {
        self.call_typed(CONTROL_CEREBELLUM_UPSERT, req).await
    }

    /// Partially updates a remote Cerebellum (`"<ns>.cerebellum.patch"`).
    pub async fn cerebellum_patch(
        &self,
        req: &CerebellumPatchRequest,
    ) -> sdk::Result<CerebellumSummary> {
        self.call_typed(CONTROL_CEREBELLUM_PATCH, req).await
    }

    /// Removes a remote Cerebellum (`"<ns>.cerebellum.remove"`).
    pub async fn cerebellum_remove(&self, id: &str) -> sdk::Result<RemoveResponse> {
        self.call_typed(
            CONTROL_CEREBELLUM_REMOVE,
            &CerebellumIdRequest { id: id.to_owned() },
        )
        .await
    }

    /// Probes connectivity and latency of a saved remote Cerebellum (`"<ns>.cerebellum.test"`),
    /// resetting any open circuit breaker when the probe succeeds.
    pub async fn cerebellum_test(&self, id: &str) -> sdk::Result<CerebellumTestReport> {
        self.call_typed(CONTROL_CEREBELLUM_TEST, &CerebellumTestRequest::by_id(id))
            .await
    }

    /// Probes connectivity and latency of an unsaved draft Cerebellum config (`"<ns>.cerebellum.test"`)
    /// without persisting to `StateStore` or `EmbodiedVault`.
    pub async fn cerebellum_test_draft(
        &self,
        draft: &CerebellumDraftSpec,
    ) -> sdk::Result<CerebellumTestReport> {
        self.call_typed(
            CONTROL_CEREBELLUM_TEST,
            &CerebellumTestRequest::by_draft(draft.clone()),
        )
        .await
    }

    /// Lists registered Bodies with live status and session state (`"<ns>.body.list"`).
    pub async fn body_list(&self, req: &BodyListRequest) -> sdk::Result<BodyListResponse> {
        self.call_typed(CONTROL_BODY_LIST, req).await
    }

    /// Inspects one Body by `body_id` (`"<ns>.body.get"`).
    pub async fn body_get(&self, body_id: &str) -> sdk::Result<BodySummary> {
        self.call_typed(
            CONTROL_BODY_GET,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    /// Registers or replaces an external Body Adapter (`"<ns>.body.upsert"`).
    pub async fn body_upsert(&self, req: &BodyUpsertRequest) -> sdk::Result<BodySummary> {
        self.call_typed(CONTROL_BODY_UPSERT, req).await
    }

    /// Partially updates an external Body Adapter (`"<ns>.body.patch"`).
    pub async fn body_patch(&self, req: &BodyPatchRequest) -> sdk::Result<BodySummary> {
        self.call_typed(CONTROL_BODY_PATCH, req).await
    }

    /// Hot-enables or disables an external Body Adapter (`"<ns>.body.set_enabled"`).
    pub async fn body_set_enabled(&self, body_id: &str, enabled: bool) -> sdk::Result<BodySummary> {
        self.call_typed(
            CONTROL_BODY_SET_ENABLED,
            &BodySetEnabledRequest {
                body_id: body_id.to_owned(),
                enabled,
            },
        )
        .await
    }

    /// Removes a Body and revokes its token (`"<ns>.body.remove"`).
    pub async fn body_remove(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        self.call_typed(
            CONTROL_BODY_REMOVE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    /// Binds a Body to a remote Cerebellum (`None` = Brain-only mode) (`"<ns>.body.bind_cerebellum"`).
    pub async fn body_bind_cerebellum(
        &self,
        req: &BodyBindCerebellumRequest,
    ) -> sdk::Result<BodySummary> {
        self.call_typed(CONTROL_BODY_BIND_CEREBELLUM, req).await
    }

    /// Mints a fresh Reverse-WS Bearer token for a Body (`"<ns>.body.token_create"`).
    pub async fn body_token_create(&self, body_id: &str) -> sdk::Result<BodyTokenCreateResponse> {
        self.call_typed(
            CONTROL_BODY_TOKEN_CREATE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    /// Revokes a Body's Reverse-WS Bearer token (`"<ns>.body.token_revoke"`).
    pub async fn body_token_revoke(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        self.call_typed(
            CONTROL_BODY_TOKEN_REVOKE,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    /// Explicitly unlocks a Body's safety lock (`"<ns>.body.unlock"`).
    pub async fn body_unlock(&self, req: &BodySafetyLockRequest) -> sdk::Result<SessionSnapshot> {
        self.call_typed(CONTROL_BODY_UNLOCK, req).await
    }

    /// Explicitly locks a Body's safety lock (`"<ns>.body.lock"`).
    pub async fn body_lock(&self, req: &BodySafetyLockRequest) -> sdk::Result<SessionSnapshot> {
        self.call_typed(CONTROL_BODY_LOCK, req).await
    }

    /// Pulls an atomic live perception snapshot (and optional `/v1/blobs` visual frames) (`"<ns>.body.sense"`).
    pub async fn body_sense(&self, req: &BodySenseRpcRequest) -> sdk::Result<BodySenseRpcResponse> {
        self.call_typed(CONTROL_BODY_SENSE, req).await
    }

    /// Lists tracked Body sessions with optional filters (`"<ns>.session.list"`).
    pub async fn session_list(&self, req: &SessionListRequest) -> sdk::Result<SessionListResponse> {
        self.call_typed(CONTROL_SESSION_LIST, req).await
    }

    /// Inspects one Body session snapshot (`"<ns>.session.inspect"`).
    pub async fn session_inspect(&self, body_id: &str) -> sdk::Result<SessionSnapshot> {
        self.call_typed(
            CONTROL_SESSION_INSPECT,
            &BodyIdRequest {
                body_id: body_id.to_owned(),
            },
        )
        .await
    }

    /// Exports bounded black-box trace ticks from `SessionRecorder` (`"<ns>.session.trace"`).
    pub async fn session_trace(
        &self,
        req: &SessionTraceRequest,
    ) -> sdk::Result<SessionTraceResponse> {
        self.call_typed(CONTROL_SESSION_TRACE, req).await
    }

    /// Forcefully detaches a Body session from its bound Bot (`"<ns>.session.detach"`).
    pub async fn session_detach(&self, req: &SessionDetachRequest) -> sdk::Result<SessionSnapshot> {
        self.call_typed(CONTROL_SESSION_DETACH, req).await
    }

    /// Triggers emergency stop (`PausedByHuman` + `EmergencyHold`) (`"<ns>.session.emergency_stop"`).
    pub async fn session_emergency_stop(
        &self,
        req: &SessionEmergencyStopRequest,
    ) -> sdk::Result<SessionEmergencyStopResponse> {
        self.call_typed(CONTROL_SESSION_EMERGENCY_STOP, req).await
    }
}

/// Typed default-namespace (`"embodied.*"`) Control Plane operations mounted on every
/// [`EmbodiedControlTransport`] (`OMachineClient`, `ExtensionCallContext`, `ExtensionSignalContext`).
#[allow(async_fn_in_trait)]
pub trait EmbodiedControlClient: EmbodiedControlTransport {
    /// Inspects embodied runtime health (`"embodied.status"`).
    async fn embodied_status(&self) -> sdk::Result<EmbodiedStatusReport>;
    /// Validates current declarative configuration (`"embodied.test_config"`).
    async fn embodied_test_config(&self) -> sdk::Result<EmbodiedConfigTestReport>;
    /// Returns built-in Cerebellum protocol descriptors and curated presets (`"embodied.cerebellum.catalog"`).
    async fn embodied_cerebellum_catalog(&self) -> sdk::Result<CerebellumCatalogResponse>;
    /// Discovers live decision models from a supported multi-model gateway (`"embodied.cerebellum.discover_models"`).
    async fn embodied_cerebellum_discover_models(
        &self,
        req: &CerebellumDiscoverModelsRequest,
    ) -> sdk::Result<CerebellumDiscoverModelsResponse>;
    /// Lists registered remote Cerebellums (`"embodied.cerebellum.list"`).
    async fn embodied_cerebellum_list(
        &self,
        req: &CerebellumListRequest,
    ) -> sdk::Result<CerebellumListResponse>;
    /// Inspects one registered remote Cerebellum (`"embodied.cerebellum.get"`).
    async fn embodied_cerebellum_get(&self, id: &str) -> sdk::Result<CerebellumSummary>;
    /// Registers or replaces a remote Cerebellum (`"embodied.cerebellum.upsert"`).
    async fn embodied_cerebellum_upsert(
        &self,
        req: &CerebellumUpsertRequest,
    ) -> sdk::Result<CerebellumSummary>;
    /// Partially updates a remote Cerebellum (`"embodied.cerebellum.patch"`).
    async fn embodied_cerebellum_patch(
        &self,
        req: &CerebellumPatchRequest,
    ) -> sdk::Result<CerebellumSummary>;
    /// Removes a remote Cerebellum (`"embodied.cerebellum.remove"`).
    async fn embodied_cerebellum_remove(&self, id: &str) -> sdk::Result<RemoveResponse>;
    /// Probes connectivity and latency of a saved remote Cerebellum (`"embodied.cerebellum.test"`),
    /// resetting any open circuit breaker when the probe succeeds.
    async fn embodied_cerebellum_test(&self, id: &str) -> sdk::Result<CerebellumTestReport>;
    /// Probes connectivity and latency of an unsaved draft Cerebellum config (`"embodied.cerebellum.test"`).
    async fn embodied_cerebellum_test_draft(
        &self,
        draft: &CerebellumDraftSpec,
    ) -> sdk::Result<CerebellumTestReport>;
    /// Lists registered Bodies (`"embodied.body.list"`).
    async fn embodied_body_list(&self, req: &BodyListRequest) -> sdk::Result<BodyListResponse>;
    /// Inspects one Body (`"embodied.body.get"`).
    async fn embodied_body_get(&self, body_id: &str) -> sdk::Result<BodySummary>;
    /// Registers or replaces an external Body Adapter (`"embodied.body.upsert"`).
    async fn embodied_body_upsert(&self, req: &BodyUpsertRequest) -> sdk::Result<BodySummary>;
    /// Partially updates an external Body Adapter (`"embodied.body.patch"`).
    async fn embodied_body_patch(&self, req: &BodyPatchRequest) -> sdk::Result<BodySummary>;
    /// Hot-enables or disables an external Body Adapter (`"embodied.body.set_enabled"`).
    async fn embodied_body_set_enabled(
        &self,
        body_id: &str,
        enabled: bool,
    ) -> sdk::Result<BodySummary>;
    /// Removes a Body (`"embodied.body.remove"`).
    async fn embodied_body_remove(&self, body_id: &str) -> sdk::Result<RemoveResponse>;
    /// Binds a Body to a remote Cerebellum (`"embodied.body.bind_cerebellum"`).
    async fn embodied_body_bind_cerebellum(
        &self,
        req: &BodyBindCerebellumRequest,
    ) -> sdk::Result<BodySummary>;
    /// Mints a Reverse-WS Bearer token (`"embodied.body.token_create"`).
    async fn embodied_body_token_create(
        &self,
        body_id: &str,
    ) -> sdk::Result<BodyTokenCreateResponse>;
    /// Revokes a Reverse-WS Bearer token (`"embodied.body.token_revoke"`).
    async fn embodied_body_token_revoke(&self, body_id: &str) -> sdk::Result<RemoveResponse>;
    /// Unlocks a Body's safety lock (`"embodied.body.unlock"`).
    async fn embodied_body_unlock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot>;
    /// Locks a Body's safety lock (`"embodied.body.lock"`).
    async fn embodied_body_lock(&self, req: &BodySafetyLockRequest)
    -> sdk::Result<SessionSnapshot>;
    /// Pulls a live perception snapshot and optional `/v1/blobs` frames (`"embodied.body.sense"`).
    async fn embodied_body_sense(
        &self,
        req: &BodySenseRpcRequest,
    ) -> sdk::Result<BodySenseRpcResponse>;
    /// Lists Body sessions (`"embodied.session.list"`).
    async fn embodied_session_list(
        &self,
        req: &SessionListRequest,
    ) -> sdk::Result<SessionListResponse>;
    /// Inspects one Body session (`"embodied.session.inspect"`).
    async fn embodied_session_inspect(&self, body_id: &str) -> sdk::Result<SessionSnapshot>;
    /// Exports black-box trace ticks (`"embodied.session.trace"`).
    async fn embodied_session_trace(
        &self,
        req: &SessionTraceRequest,
    ) -> sdk::Result<SessionTraceResponse>;
    /// Forcefully detaches a Body session (`"embodied.session.detach"`).
    async fn embodied_session_detach(
        &self,
        req: &SessionDetachRequest,
    ) -> sdk::Result<SessionSnapshot>;
    /// Triggers emergency stop (`"embodied.session.emergency_stop"`).
    async fn embodied_session_emergency_stop(
        &self,
        req: &SessionEmergencyStopRequest,
    ) -> sdk::Result<SessionEmergencyStopResponse>;
}

impl<T: EmbodiedControlTransport + Sized> EmbodiedControlClient for T {
    async fn embodied_status(&self) -> sdk::Result<EmbodiedStatusReport> {
        EmbodiedControlHandle::default_namespace(self)
            .status()
            .await
    }

    async fn embodied_test_config(&self) -> sdk::Result<EmbodiedConfigTestReport> {
        EmbodiedControlHandle::default_namespace(self)
            .test_config()
            .await
    }

    async fn embodied_cerebellum_catalog(&self) -> sdk::Result<CerebellumCatalogResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_catalog()
            .await
    }

    async fn embodied_cerebellum_discover_models(
        &self,
        req: &CerebellumDiscoverModelsRequest,
    ) -> sdk::Result<CerebellumDiscoverModelsResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_discover_models(req)
            .await
    }

    async fn embodied_cerebellum_list(
        &self,
        req: &CerebellumListRequest,
    ) -> sdk::Result<CerebellumListResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_list(req)
            .await
    }

    async fn embodied_cerebellum_get(&self, id: &str) -> sdk::Result<CerebellumSummary> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_get(id)
            .await
    }

    async fn embodied_cerebellum_upsert(
        &self,
        req: &CerebellumUpsertRequest,
    ) -> sdk::Result<CerebellumSummary> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_upsert(req)
            .await
    }

    async fn embodied_cerebellum_patch(
        &self,
        req: &CerebellumPatchRequest,
    ) -> sdk::Result<CerebellumSummary> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_patch(req)
            .await
    }

    async fn embodied_cerebellum_remove(&self, id: &str) -> sdk::Result<RemoveResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_remove(id)
            .await
    }

    async fn embodied_cerebellum_test(&self, id: &str) -> sdk::Result<CerebellumTestReport> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_test(id)
            .await
    }

    async fn embodied_cerebellum_test_draft(
        &self,
        draft: &CerebellumDraftSpec,
    ) -> sdk::Result<CerebellumTestReport> {
        EmbodiedControlHandle::default_namespace(self)
            .cerebellum_test_draft(draft)
            .await
    }

    async fn embodied_body_list(&self, req: &BodyListRequest) -> sdk::Result<BodyListResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .body_list(req)
            .await
    }

    async fn embodied_body_get(&self, body_id: &str) -> sdk::Result<BodySummary> {
        EmbodiedControlHandle::default_namespace(self)
            .body_get(body_id)
            .await
    }

    async fn embodied_body_upsert(&self, req: &BodyUpsertRequest) -> sdk::Result<BodySummary> {
        EmbodiedControlHandle::default_namespace(self)
            .body_upsert(req)
            .await
    }

    async fn embodied_body_patch(&self, req: &BodyPatchRequest) -> sdk::Result<BodySummary> {
        EmbodiedControlHandle::default_namespace(self)
            .body_patch(req)
            .await
    }

    async fn embodied_body_set_enabled(
        &self,
        body_id: &str,
        enabled: bool,
    ) -> sdk::Result<BodySummary> {
        EmbodiedControlHandle::default_namespace(self)
            .body_set_enabled(body_id, enabled)
            .await
    }

    async fn embodied_body_remove(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .body_remove(body_id)
            .await
    }

    async fn embodied_body_bind_cerebellum(
        &self,
        req: &BodyBindCerebellumRequest,
    ) -> sdk::Result<BodySummary> {
        EmbodiedControlHandle::default_namespace(self)
            .body_bind_cerebellum(req)
            .await
    }

    async fn embodied_body_token_create(
        &self,
        body_id: &str,
    ) -> sdk::Result<BodyTokenCreateResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .body_token_create(body_id)
            .await
    }

    async fn embodied_body_token_revoke(&self, body_id: &str) -> sdk::Result<RemoveResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .body_token_revoke(body_id)
            .await
    }

    async fn embodied_body_unlock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot> {
        EmbodiedControlHandle::default_namespace(self)
            .body_unlock(req)
            .await
    }

    async fn embodied_body_lock(
        &self,
        req: &BodySafetyLockRequest,
    ) -> sdk::Result<SessionSnapshot> {
        EmbodiedControlHandle::default_namespace(self)
            .body_lock(req)
            .await
    }

    async fn embodied_body_sense(
        &self,
        req: &BodySenseRpcRequest,
    ) -> sdk::Result<BodySenseRpcResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .body_sense(req)
            .await
    }

    async fn embodied_session_list(
        &self,
        req: &SessionListRequest,
    ) -> sdk::Result<SessionListResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .session_list(req)
            .await
    }

    async fn embodied_session_inspect(&self, body_id: &str) -> sdk::Result<SessionSnapshot> {
        EmbodiedControlHandle::default_namespace(self)
            .session_inspect(body_id)
            .await
    }

    async fn embodied_session_trace(
        &self,
        req: &SessionTraceRequest,
    ) -> sdk::Result<SessionTraceResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .session_trace(req)
            .await
    }

    async fn embodied_session_detach(
        &self,
        req: &SessionDetachRequest,
    ) -> sdk::Result<SessionSnapshot> {
        EmbodiedControlHandle::default_namespace(self)
            .session_detach(req)
            .await
    }

    async fn embodied_session_emergency_stop(
        &self,
        req: &SessionEmergencyStopRequest,
    ) -> sdk::Result<SessionEmergencyStopResponse> {
        EmbodiedControlHandle::default_namespace(self)
            .session_emergency_stop(req)
            .await
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
