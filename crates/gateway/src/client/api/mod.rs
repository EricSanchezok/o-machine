// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetric zero-cost `Copy` domain sub-clients for O-Machine's Control Plane and host Syscalls,
//! mirroring `kernel::gateway::control::*` 1:1.

mod blobs;
mod bots;
mod extensions;
mod host;
mod identity;
mod inference;
mod oracle;
mod runtime;
mod secrets;
mod signals;
mod skills;
mod slots;
mod state;
mod telemetry;
mod timeline;
mod tokens;

use std::time::Duration;

use proto::Value;
use serde_json::json;

use super::{ControlCallMeta, OMachineClient};
use crate::error::{GatewayError, Result};

pub use blobs::{BlobChunk, BlobInspection, BlobsApi};
pub use bots::BotsApi;
pub use extensions::ExtensionsApi;
pub use host::HostApi;
pub use identity::{CreatedPairingTicket, IdentityApi, PairOptions, PairedClient, PairingApi};
pub use inference::InferenceApi;
pub use oracle::OracleApi;
pub use proto::HOST_CONTROL_NAMESPACE;
pub use proto::capability::{AgentExposure, CapabilityGroupSummary};
pub use proto::control::{
    BlobDisposition, BlobPresignReceipt, BlobPresignRequest, BlobSweepReport, BotSpawnRequest,
    BotTalkReceipt, BotTalkRequest, CapabilitySnapshot, ChannelLedgerSummary, ControlActionSpec,
    ControlListRequest, ControlListScope, ControlServiceSpec, ControlServiceSummary, DoctorCheck,
    DoctorReport, DoctorStatus, EventAppendReceipt, EventAppendRequest, EventAppendRole,
    EventGetRequest, EventGetResponse, EventPage, EventSearchPage, EventSearchRequest,
    ModelSnapshot, StateEntry, StateScanPage, StatusSnapshot, SurfaceCapabilitySummary,
    SurfaceSlotSummary, TimelineCompactReceipt, TimelineCompactRequest, TimelineContextSnapshot,
    TimelineSubmitReceipt, TimelineSubmitRequest, TimelineSurfaceSnapshot, TokenWhoami,
};
pub use proto::extension::{
    ConfigApplyAction, ConfigCondition, ConfigEvaluation, ConfigFieldSpec, ConfigFieldType,
    ConfigReloadMode, ConfigSuggestionSource, ExtensionConfigPatchRequest,
    ExtensionConfigPatchResult, ExtensionConfigSchema, ExtensionConfigSnapshot,
    ExtensionConfigTestRequest, ExtensionConfigTestResult, ExtensionConfigView,
    ExtensionManagement, SecretFieldStatus,
};
pub use proto::identity::{IdentitySignRequest, IdentitySignature};
pub use proto::oracle::{
    CatalogModelSummary, CatalogProviderSummary, CatalogRefreshResult, DraftProviderProbe,
    InferenceGenerateRequest, InferenceGenerateResult, InferenceTarget, ModelOverride,
    ModelPricing, ModelSlot, ORACLE_CONTROL_NAMESPACE, OracleProbeRequest, ProbeReport,
    ProviderDeleteResult, ProviderDetail, ProviderOrigin, ProviderPutRequest, ProviderPutResult,
    ProviderResetResult, ProviderSummary, ReasoningEffort, RouteDeleteResult, RoutePutRequest,
    RoutePutResult, RouteResetResult, RouteSummary, RouteTarget, WireProtocol,
};
pub use proto::pairing::CreatePairingRequest;
pub use proto::permissions::{CreateTokenRequest, CreatedToken, RotateTokenRequest, RotatedToken};
pub use proto::policy::{
    BotPolicy, BotPolicyLayer, BotPolicyPatch, CapabilitySelector, HookSelector,
    MOUNT_POLICY_LAYER, PolicyRule, SkillSelector, SlotSelector,
};
pub use proto::signal::{
    RuntimeChangeKind, SignalEmitReceipt, SignalEmitRequest, SignalSpec, SignalSummary,
    TokenRevocationReason,
};
pub use proto::skill::{
    IGNORED_SKILL_ENTRIES, RemoteSkillSpec, ResolvedSkillMetadata, SkillFile, SkillFrontmatter,
    SkillListResponse, SkillPutFile, SkillPutRequest, SkillRecord, SkillSummary,
    infer_skill_name_from_path, parse_skill_frontmatter, resolve_skill_metadata,
};
pub use proto::store::BotPatch;
pub use runtime::{ConfigApi, RuntimeApi};
pub use secrets::SecretsApi;
pub use signals::SignalsApi;
pub use skills::{LocalSkillFile, SkillPutTreeOutcome, SkillsApi};
pub use slots::SlotsApi;
pub use state::StateApi;
pub use telemetry::TelemetryApi;
pub use timeline::TimelineApi;
pub use tokens::TokensApi;

impl OMachineClient {
    /// Invokes a Control Plane RPC and maps `ok == false` payloads to structured [`GatewayError`].
    pub async fn control_ok(&self, op: &str, payload: Value) -> Result<Value> {
        let resp = self.control(op, payload).await?;
        unwrap_control_response(op, resp)
    }

    /// Invokes a Control Plane RPC with optional `parent_call_id` and unwraps the JSON payload.
    pub async fn control_ok_with_parent(
        &self,
        op: &str,
        payload: Value,
        parent_call_id: Option<String>,
    ) -> Result<Value> {
        self.control_ok_with_meta(
            op,
            payload,
            ControlCallMeta {
                parent_call_id,
                parent_signal_id: None,
            },
        )
        .await
    }

    /// Invokes a Control Plane RPC with explicit causal metadata and unwraps the JSON payload.
    pub async fn control_ok_with_meta(
        &self,
        op: &str,
        payload: Value,
        meta: ControlCallMeta,
    ) -> Result<Value> {
        let resp = self.control_with_meta(op, payload, meta).await?;
        unwrap_control_response(op, resp)
    }

    pub(crate) async fn control_ok_with_timeout(
        &self,
        op: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let resp = self.control_with_timeout(op, payload, timeout).await?;
        unwrap_control_response(op, resp)
    }

    /// Fetches a full runtime status snapshot (`"status"`).
    pub async fn status(&self) -> Result<StatusSnapshot> {
        let payload = self.control_ok("status", json!({})).await?;
        decode_value("status", payload)
    }

    /// Returns the hot-reloadable runtime configuration sub-client (`config.*`).
    #[inline]
    pub const fn config(&self) -> ConfigApi<'_> {
        ConfigApi(self)
    }

    /// Returns the static prompt slot sub-client (`slot.*`).
    #[inline]
    pub const fn slots(&self) -> SlotsApi<'_> {
        SlotsApi(self)
    }

    /// Returns the Signal Bus Control Plane sub-client (`signal.list`, `signal.emit`).
    #[inline]
    pub const fn signals(&self) -> SignalsApi<'_> {
        SignalsApi(self)
    }

    /// Returns the cloud-authoritative Skill catalog sub-client (`skill.*`).
    #[inline]
    pub const fn skills(&self) -> SkillsApi<'_> {
        SkillsApi(self)
    }

    /// Returns the key-value state store sub-client (`state.*`).
    #[inline]
    pub const fn state(&self) -> StateApi<'_> {
        StateApi(self)
    }

    /// Returns the binary blob plane & GC sub-client (`/v1/blobs` + `blob.sweep`).
    #[inline]
    pub const fn blobs(&self) -> BlobsApi<'_> {
        BlobsApi(self)
    }

    /// Returns the host secret store sub-client (`secret.*`).
    #[inline]
    pub const fn secrets(&self) -> SecretsApi<'_> {
        SecretsApi(self)
    }

    /// Returns the timeline ingestion, cancellation, and event query sub-client (`timeline.*`, `event.*`).
    #[inline]
    pub const fn timeline(&self) -> TimelineApi<'_> {
        TimelineApi(self)
    }

    /// Returns the single-shot metered LLM generation sub-client (`inference.*`).
    #[inline]
    pub const fn inference(&self) -> InferenceApi<'_> {
        InferenceApi(self)
    }

    /// Returns the host remote LLM provider, route, catalog, and probe sub-client (`oracle.*`).
    #[inline]
    pub const fn oracle(&self) -> OracleApi<'_> {
        OracleApi(self)
    }

    /// Returns the specialist Bot lifecycle sub-client (`bot.*`).
    #[inline]
    pub const fn bots(&self) -> BotsApi<'_> {
        BotsApi(self)
    }

    /// Returns the bearer token management sub-client (`token.*`).
    #[inline]
    pub const fn tokens(&self) -> TokensApi<'_> {
        TokensApi(self)
    }

    /// Returns the cryptographic machine identity sub-client (`/v1/identity`, `identity.*`).
    #[inline]
    pub const fn identity(&self) -> IdentityApi<'_> {
        IdentityApi(self)
    }

    /// Returns the pairing ticket management sub-client (`pair.*`).
    #[inline]
    pub const fn pairing(&self) -> PairingApi<'_> {
        PairingApi(self)
    }

    /// Returns the host-supervised extension management sub-client (`ext.*`).
    #[inline]
    pub const fn extensions(&self) -> ExtensionsApi<'_> {
        ExtensionsApi(self)
    }

    /// Returns the host-owned daemon diagnostics sub-client (`host.*`).
    #[inline]
    pub const fn host(&self) -> HostApi<'_> {
        HostApi(self)
    }

    /// Returns the runtime inventory introspection sub-client (`model.*`, `capability.*`, `hook.*`).
    #[inline]
    pub const fn runtime(&self) -> RuntimeApi<'_> {
        RuntimeApi(self)
    }

    /// Returns the billing and usage telemetry sub-client (`usage.*`).
    #[inline]
    pub const fn telemetry(&self) -> TelemetryApi<'_> {
        TelemetryApi(self)
    }
}

pub(super) fn unwrap_control_response(
    op: &str,
    resp: proto::wire::ControlResponse,
) -> Result<Value> {
    if !resp.ok {
        return Err(control_failure_error(op, &resp.payload));
    }
    Ok(resp.payload)
}

pub(super) fn control_failure_error(op: &str, payload: &Value) -> GatewayError {
    let msg = payload
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("control operation failed");
    let retryable = payload
        .get("retryable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match payload.get("code").and_then(Value::as_str) {
        Some("unauthorized") => GatewayError::Unauthorized(msg.to_owned()),
        Some("invalid_argument" | "invalid_id") => GatewayError::InvalidArgument(msg.to_owned()),
        Some(
            "not_found"
            | "capability_not_found"
            | "bot_not_found"
            | "blob_not_found"
            | "model_not_found",
        ) => GatewayError::NotFound(msg.to_owned()),
        Some("control_timeout" | "capability_timeout") => GatewayError::Timeout(msg.to_owned()),
        Some("signal_rate_limited") => GatewayError::RateLimited {
            retry_after_secs: payload.get("retry_after_secs").and_then(Value::as_u64),
            message: msg.to_owned(),
        },
        Some(code) => GatewayError::Control {
            op: op.to_owned(),
            code: code.to_owned(),
            message: msg.to_owned(),
            retryable,
        },
        None => GatewayError::Control {
            op: op.to_owned(),
            code: "control_error".to_owned(),
            message: msg.to_owned(),
            retryable,
        },
    }
}

pub(super) fn decode_value<T: serde::de::DeserializeOwned>(op: &str, value: Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode {op} response failed: {err}")))
}

pub(super) fn decode_field<T: serde::de::DeserializeOwned>(
    op: &str,
    mut payload: Value,
    field: &str,
) -> Result<T> {
    let inner = payload
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or_else(|| GatewayError::Codec(format!("{op} response missing '{field}'")))?;
    decode_value(op, inner)
}
