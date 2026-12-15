// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal real-time embodied dual-brain runtime extension (`om-ext-embodied`) for O-Machine.
//!
//! Architecture & governance: [ADR 0025](../../docs/decisions/0025-embodied-extension-architecture.md)
//! and [Spec 0025](../../docs/specs/0025-embodied-extension.md).
//!
//! Minimal public API surface:
//! - [`contract`]: Pure serializable Body Protocol (`om-body/0-beta`), Cerebellum Policy
//!   Interface, Control RPC, and Bot tool DTOs + validators.
//! - [`config::EmbodiedRuntimeConfig`]: Declarative hot-reloadable configuration.
//! - [`client::EmbodiedControlClient`]: Typed `embodied.*` Control Plane trait for [`sdk::OMachineClient`].
//! - [`env`]: Sole `OMACHINE_EMBODIED_*` process environment registry (`ENV_SPECS`).
//! - Under `feature = "host"`: [`EmbodiedManager`], [`EmbodiedLayout`], [`EmbodiedVault`],
//!   [`EmbodiedMasterKey`], [`BlobBridge`], [`MediaFrameCodec`], [`MediaFrameHeader`],
//!   [`MediaKindByte`], [`DecodedMediaFrame`].
//! - Under `feature = "client"`: [`cli`].

#[cfg(feature = "host")]
pub mod blob_bridge;
#[cfg(feature = "host")]
mod body;
#[cfg(feature = "host")]
mod cerebellum;
#[cfg(feature = "client")]
pub mod cli;
pub mod client;
pub mod config;
pub mod contract;
pub mod env;
#[cfg(feature = "host")]
mod handler;
#[cfg(feature = "host")]
mod host_port;
#[cfg(feature = "host")]
pub mod layout;
#[cfg(feature = "host")]
mod session;
#[cfg(feature = "host")]
pub mod vault;

#[cfg(feature = "host")]
pub use blob_bridge::{BlobBridge, UploadedBlob};
#[cfg(feature = "host")]
pub use body::{
    DecodedMediaFrame, MediaFrameCodec, MediaFrameHeader, MediaKindByte, OMBF_MAGIC, OMBF_VERSION,
};
pub use client::{EmbodiedControlClient, EmbodiedControlHandle, EmbodiedControlTransport};
pub use config::EmbodiedRuntimeConfig;
pub use contract::{
    ActionChunkPayload, ActionDimensionSpec, ActionMode, ActionSpaceSpec, ActiveExecution,
    AttachToolArgs, BODY_PROTOCOL_VERSION, BodyActivityEvent, BodyActivityPhase,
    BodyBindCerebellumRequest, BodyBlobAttachment, BodyControlCommand, BodyControlMode, BodyEvent,
    BodyExecuteAck, BodyExecuteCommand, BodyExecutePayload, BodyExecuteStatus, BodyHandshake,
    BodyHandshakeAck, BodyIdRequest, BodyInboundEnvelope, BodyInvokeToolCommand, BodyListRequest,
    BodyListResponse, BodyOutboundEnvelope, BodyPatchRequest, BodyPerceptionFrame, BodyProjection,
    BodyProjectionContext, BodyProjectionTopic, BodySafetyLockRequest, BodySenseRequest,
    BodySenseRpcRequest, BodySenseRpcResponse, BodySetEnabledRequest, BodySkillFileSpec,
    BodySkillSpec, BodySpec, BodySummary, BodyTokenCreateResponse, BodyToolCancelCommand,
    BodyToolPart, BodyToolProgress, BodyToolResult, BodyTransportSpec, BodyUpsertRequest,
    CONTROL_BODY_SET_ENABLED, CerebellumActionRequest, CerebellumCatalogPresetModel,
    CerebellumCatalogProtocol, CerebellumCatalogResponse, CerebellumChunkSpec,
    CerebellumConfidence, CerebellumDecision, CerebellumDirectiveInput,
    CerebellumDiscoverModelsRequest, CerebellumDiscoverModelsResponse, CerebellumDraftSpec,
    CerebellumEscalation, CerebellumIdRequest, CerebellumListRequest, CerebellumListResponse,
    CerebellumMediaFrame, CerebellumPatchRequest, CerebellumPerceptionInput, CerebellumProtocol,
    CerebellumProtocolCategory, CerebellumSpec, CerebellumStepRequest, CerebellumStepResponse,
    CerebellumSummary, CerebellumTestReport, CerebellumTestRequest, CerebellumTrajectoryRun,
    CerebellumUpsertRequest, CerebellumUsage, DEFAULT_EMBODIED_GROUP,
    DEFAULT_TOOL_BLOB_INPUT_MAX_BYTES, DecisionAxisSpec, DetachToolArgs, DialogueChannel,
    Directive, DisconnectPolicy, DiscoveredCerebellumModel, DiscreteOption,
    EMBODIED_CONTROL_NAMESPACE, EMBODIED_EXTENSION_ID, EmbodiedBodyOfflineSignal,
    EmbodiedBodyOnlineSignal, EmbodiedConfigTestReport, EmbodiedEmergencySource, EmbodiedError,
    EmbodiedRegistryAction, EmbodiedRegistryChangedSignal, EmbodiedRegistryEntity,
    EmbodiedSafetyLockChangedSignal, EmbodiedSenseFrame, EmbodiedSessionChangeKind,
    EmbodiedSessionChangedSignal, EmbodiedSessionEmergencySignal, EmbodiedSessionEscalatedSignal,
    EmbodiedStatusReport, EscalationUrgency, HOOK_EMBODIED_STATE, HysteresisDecisionKind,
    HysteresisHint, LABEL_EMBODIED_BODY, ListBodiesToolArgs, MAX_CEREBELLUM_GUIDANCE_BYTES,
    MAX_HANDSHAKE_SCHEMA_BYTES, MAX_TOOL_BLOB_INPUT_BYTES, MAX_TOTAL_TOOL_BLOB_INPUT_BYTES,
    MediaFrameRef, MediaStreamSpec, NamedTensor, ObserveToolArgs, RemoveResponse, Result,
    SIGNAL_BODY_OFFLINE, SIGNAL_BODY_ONLINE, SIGNAL_REGISTRY_CHANGED, SIGNAL_SESSION_CHANGED,
    SIGNAL_SESSION_EMERGENCY, SIGNAL_SESSION_ESCALATED, SIGNAL_SESSION_SAFETY_LOCK_CHANGED,
    SIGNAL_SUFFIX_BODY_OFFLINE, SIGNAL_SUFFIX_BODY_ONLINE, SIGNAL_SUFFIX_REGISTRY_CHANGED,
    SIGNAL_SUFFIX_SESSION_CHANGED, SIGNAL_SUFFIX_SESSION_EMERGENCY,
    SIGNAL_SUFFIX_SESSION_ESCALATED, SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED, STATE_PREFIX_WORK,
    SensoryCue, SessionDetachRequest, SessionEmergencyStopRequest, SessionEmergencyStopResponse,
    SessionListRequest, SessionListResponse, SessionSnapshot, SessionState, SessionTraceEntry,
    SessionTraceRequest, SessionTraceResponse, SetDirectiveToolArgs, StopToolArgs, TOOL_ATTACH,
    TOOL_DETACH, TOOL_LIST_BODIES, TOOL_OBSERVE, TOOL_SET_DIRECTIVE, TOOL_STOP, ToolBlobInputSpec,
    Utterance, body_dynamic_group_name, control_service_spec, effective_body_group_requires,
    resolve_cerebellum_endpoint, sanitize_untrusted_text, signal_name, signal_specs,
    validate_body_handshake, validate_cerebellum_spec, validate_env_key, validate_env_map,
    validate_identifier, validate_secret_env_update, wrap_untrusted_body_telemetry,
};
#[cfg(feature = "host")]
pub use handler::EmbodiedManager;
#[cfg(feature = "host")]
pub use layout::EmbodiedLayout;
#[cfg(feature = "host")]
pub use vault::{EmbodiedMasterKey, EmbodiedVault};
