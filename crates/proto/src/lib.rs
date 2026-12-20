// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable domain and three-plane wire contracts for O-Machine.
//!
//! Module dependency order inside `proto` is strictly acyclic:
//! `id` / `permissions` / `time` <- `actor` <- `capability` <- `event` <- `hook` <- `skill` <- `policy`
//! <- `identity` <- `pairing` <- `telemetry` <- `oracle` <- `store` <- `runtime` <- `control`
//! <- `signal` <- `wire` <- `extension` <- `compat`.

pub mod actor;
#[cfg(feature = "cancel")]
pub mod cancel;
pub mod capability;
pub mod compat;
pub mod contact;
pub mod contract;
pub mod control;
pub mod event;
pub mod extension;
pub mod hook;
pub mod id;
pub mod identity;
pub mod oracle;
pub mod pairing;
pub mod permissions;
pub mod policy;
pub mod runtime;
pub mod signal;
pub mod skill;
pub mod store;
pub mod telemetry;
pub mod time;
pub mod wire;

pub use actor::Actor;
pub use bytes::Bytes;
#[cfg(feature = "cancel")]
pub use cancel::{CancelGuard, CancelToken};
pub use capability::{
    AgentExposure, CapabilityEffect, InvocationChannel, InvocationSurface,
    WORKSPACE_EXEC_OPERATION, WORKSPACE_INTERFACE_NAME, WORKSPACE_PROC_OPERATION,
    derive_cli_group_aliases, format_cli_capability_command, is_workspace_shell_capability,
    requires_workspace_exec, validate_capability_group_contracts, validate_interface_requirements,
};
pub use compat::{Upcast, WIRE_SCHEMA_VERSION};
pub use contact::{
    CONTACT_ENVELOPE_VERSION, CONTACT_INVITATION_URI_MAX_BYTES, CONTACT_INVITATION_URI_PREFIX,
    CONTACT_MAX_ATTACHMENT_BYTES, CONTACT_MAX_ENVELOPE_BYTES, CONTACT_MAX_MESSAGE_PARTS,
    CONTACT_MAX_TEXT_BYTES, CONTACT_MEMORY_MAX_SNIPPETS, CONTACT_MEMORY_QUERY_MAX_BYTES,
    CONTACT_MEMORY_RESPONSE_MAX_BYTES, CONTACT_MESSAGE_TTL_SECS, ContactAttachment,
    ContactClientRequest, ContactEnvelope, ContactGatewayIngress, ContactGatewayReceipt,
    ContactInvitation, ContactInvitationLink, ContactInvitationRedemption,
    ContactInvitationRedemptionReceipt, ContactInvitationUriError, ContactMemoryRecallRequest,
    ContactMemoryRecallResponse, ContactMessagePart, ContactRelationship, ContactUnsignedEnvelope,
    ContactUnsignedInvitation, ContactUnsignedInvitationRedemption, valid_profile_id,
    validate_contact_envelope, validate_contact_memory_recall_request,
    validate_contact_memory_recall_response,
};
pub use contract::{
    ContractId, ContractVersion, ExtensionFeature, InterfaceContract, InterfaceFilter,
    InterfaceRequirement, MAX_INTERFACE_REQUIREMENTS, MAX_REQUIREMENT_OPERATIONS,
    MAX_SIGNAL_CONTRACT_FAMILY_LEN, SemVer, SignalContract, SignalContractFilter, compare_semver,
    is_valid_signal_contract_family,
};
pub use control::{
    BlobDisposition, BlobPresignReceipt, BlobPresignRequest, BotCapabilityEntry,
    BotCapabilityInvokeRequest, BotCapabilityInvokeResponse, BotCapabilityListResponse,
    BotTalkReceipt, ChannelLedgerSummary, ControlActionSpec, ControlListRequest, ControlListScope,
    ControlServiceSpec, ControlServiceSummary, DEFAULT_BLOB_PRESIGN_TTL_SECS,
    DEFAULT_MAX_BLOB_UPLOAD_BYTES, DoctorCheck, DoctorReport, DoctorStatus, EventAppendReceipt,
    EventAppendRequest, EventAppendRole, EventGetRequest, EventGetResponse, EventSearchPage,
    EventSearchRequest, MAX_BLOB_PRESIGN_TTL_SECS, MIN_BLOB_PRESIGN_TTL_SECS,
    SurfaceCapabilitySummary, SurfaceSlotSummary, TimelineCompactReceipt, TimelineCompactRequest,
    TimelineContextSnapshot, TimelineSurfaceSnapshot, TokenWhoami,
};
pub use event::{CapabilityOutput, Priority, StreamFrame, TrajectoryTrigger};
pub use extension::{
    BUNDLE_SIGNATURE_FILE, BUNDLE_SIGNATURE_SCHEMA_VERSION, BundleSignature, BundleSignatureClaim,
    ConfigApplyAction, ConfigCondition, ConfigEvaluation, ConfigFieldSpec, ConfigFieldType,
    ConfigReloadMode, ConfigSuggestionSource, EXT_CONTROL_NAMESPACE, EXTENSION_LOCKFILE_NAME,
    EXTENSION_LOCKFILE_SCHEMA_VERSION, EXTENSION_MANIFEST_FILE, EXTENSION_MANIFEST_SCHEMA_VERSION,
    EXTENSION_TRUST_STORE_SCHEMA_VERSION, ExtensionConfigPatchRequest, ExtensionConfigPatchResult,
    ExtensionConfigSchema, ExtensionConfigSnapshot, ExtensionConfigTestRequest,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionContractsSection,
    ExtensionDependencyEdge, ExtensionDependencyGraph, ExtensionDependencyGraphView,
    ExtensionDependencyNode, ExtensionDetail, ExtensionInstallRequest, ExtensionInstallResult,
    ExtensionInstallSource, ExtensionLockfile, ExtensionManagement, ExtensionManifest,
    ExtensionPermissionsSection, ExtensionRegistryIndex, ExtensionRemoveResult,
    ExtensionRollbackResult, ExtensionRuntimeState, ExtensionRuntimeTarget, ExtensionSummary,
    ExtensionTrustAddRequest, ExtensionTrustPolicy, ExtensionTrustStore, LockedExtensionEntry,
    MAX_EXTENSION_DESCRIPTION_BYTES, MAX_EXTENSION_METADATA_BYTES, OFFICIAL_RELEASE_KEY_ID,
    OFFICIAL_RELEASE_PUBLIC_KEY, REGISTRY_SCHEMA_VERSION, RegistryArtifact, RegistryEnvelopeClaim,
    RegistryExtensionEntry, SecretFieldStatus, TrustedKeyRecord, TrustedKeyRole,
    ValidatedConfigPatch, current_platform_target, is_forbidden_pass_env_key,
    is_valid_config_field_key, is_valid_platform_target, is_valid_sha256_hex,
    normalize_extension_metadata_field,
};
pub use id::{
    BlobId, BotId, ExtensionId, IdError, MACHINE_ID_PREFIX, MAX_PUBLISHER_ID_LEN, MachineId,
    OFFICIAL_PUBLISHER, PackageId, SourceId, is_valid_publisher_id,
};
pub use oracle::{InferenceTarget, ModelSlot, ORACLE_CONTROL_NAMESPACE, ReasoningEffort};
pub use permissions::{
    CreateTokenRequest, CreatedToken, ExtensionPermissions, HOST_CONTROL_NAMESPACE,
    MAX_TOKEN_ROTATE_GRACE_SECS, MAX_TOKEN_TTL_SECS, PermissionDiff, PlaneAccess,
    RotateTokenRequest, RotatedToken, SELF_NAMESPACE_TOKEN, SyscallScope, TokenPolicy,
    TokenSummary, UpcallKind, is_valid_control_call_interface_pattern, is_valid_control_interface,
    is_valid_self_namespace_template, parse_control_call_interface_pattern,
    resolve_extension_control_namespace, resolve_self_namespace_template,
};
pub use signal::{
    CustomSignal, DEFAULT_MAX_SIGNAL_PAYLOAD_BYTES, Signal, SignalChannel, SignalEmitReceipt,
    SignalEmitRequest, SignalFilter, SignalSpec, SignalSummary, SignalTopic, TokenRevocationReason,
};

/// Dynamic JSON value shared across structured payloads and arguments.
pub type Value = serde_json::Value;

/// Key-value object map used for extensible metadata and model parameters.
pub type Map<K, V> = serde_json::Map<K, V>;
