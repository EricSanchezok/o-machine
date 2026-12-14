// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal extension discovery (`ext.list`, `control.list`, `signal.list`), declarative
//! configuration (`ext.config.*`), generic Control Plane RPC pass-through, and live
//! `Signal::Custom` streaming contracts.
//!
//! Enables Homie to work dynamically with `memory@1.0`, `scheduler@1.0`, `todo@1.0`,
//! `embodied@1.0`, `realtime@1.0`, or any future third-party extension with zero compile-time coupling.

use std::fmt;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Runtime health status of a mounted extension on `oms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionHealth {
    /// Extension is online and serving upcalls.
    Running,
    /// Extension awaits declarative `[config]` secrets/settings.
    NeedsConfig,
    /// Extension awaits upstream contract providers.
    NeedsDependencies,
    /// Extension is disabled or offline.
    Stopped,
    /// Extension exited or failed health verification.
    Failed,
}

/// Whether an extension is supervised by `oms` or connected externally as a sidecar / remote node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionManagementKind {
    /// Installed and supervised locally by `oms`'s `ExtensionHost`.
    Supervised,
    /// Externally hosted sidecar or remote paired device node.
    External,
}

/// Summary item for one extension reported by `oms` (`ext.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionItem {
    /// Local mount `ExtensionId`.
    pub id: String,
    /// Global `PackageId` (e.g. `omachine/memory`), when known.
    pub package_id: String,
    /// Human-readable extension name.
    pub name: String,
    /// Concise self-declared summary from `extension.toml` or registration handshake, if provided.
    pub description: Option<String>,
    /// Current health state.
    pub health: ExtensionHealth,
    /// Semantic version string.
    pub version: String,
    /// Management posture (`supervised` vs `external`).
    pub management: ExtensionManagementKind,
    /// Whether the extension is enabled (supervised) or active (external).
    pub enabled: bool,
    /// Whether the extension currently holds an active live `WS /v1/extension` session.
    pub connected: bool,
    /// Active Control Plane namespaces registered by this extension (e.g. `["memory"]`).
    pub control_namespaces: Vec<String>,
    /// Versioned `InterfaceContract` and `SignalContract` identifiers provided (e.g. `"memory@1.0"`,
    /// `"signal:memory@1.0"`).
    pub provides: Vec<String>,
}

/// Summary of one live Control Plane action exposed by an extension (`control.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ControlActionItem {
    /// Action suffix within its owning namespace (e.g. `"search"`, `"list"`, `"dream"`).
    pub action: String,
    /// Human-readable description of what this action does.
    pub description: String,
}

/// Live Control Plane service discovered via `control.list` (`scope = "extensions"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ControlServiceItem {
    /// Registered Control Plane namespace (e.g. `"memory"`, `"scheduler"`, `"todo"`).
    pub namespace: String,
    /// Optional versioned `InterfaceContract` (e.g. `"memory@1.0"`), decoupled from `--as` IDs.
    pub interface: Option<String>,
    /// Concise service description.
    pub description: String,
    /// Declared actions available under `<namespace>.<action>`.
    pub actions: Vec<ControlActionItem>,
}

/// Live custom signal descriptor discovered via `signal.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct SignalDescriptor {
    /// Non-reserved `<namespace>.<event>` signal name (e.g. `"memory.entry.created"`).
    pub name: String,
    /// Optional versioned `SignalContract` (e.g. `"signal:memory@1.0"`).
    pub contract: Option<String>,
    /// Owning extension `SourceId`, when declared by an extension.
    pub owner: Option<String>,
    /// Concise human-readable description.
    pub description: String,
}

/// Live custom signal received from any extension over `WS /v1/signal` (`Signal::Custom`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSignalEvent {
    /// Server-assigned monotonic signal identifier (e.g. `"sig_42"`).
    pub id: String,
    /// Hierarchical `<namespace>.<event>` signal name (e.g. `"memory.entry.created"`).
    pub name: String,
    /// Matched versioned `SignalContract` from `signal.list` (e.g. `"signal:memory@1.0"`), if declared.
    pub contract: Option<String>,
    /// Authenticated publisher actor label (`"ext:memory"`, `"control:..."`, etc.).
    pub source_label: String,
    /// Server-stamped Unix epoch timestamp in milliseconds.
    #[ts(type = "number")]
    pub ts_ms: i64,
    /// Serialized JSON payload emitted by the extension.
    pub payload_json: String,
}

/// Universal extension catalog and recent live custom signal snapshot.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionsSnapshot {
    /// Mounted cloud and external extensions discovered via `ext.list`.
    pub extensions: Vec<ExtensionItem>,
    /// Live extension Control Plane services discovered via `control.list`.
    pub control_services: Vec<ControlServiceItem>,
    /// Live custom signal declarations discovered via `signal.list`.
    pub declared_signals: Vec<SignalDescriptor>,
    /// Bounded ring buffer of recently received custom extension signals (newest last).
    pub recent_signals: Vec<ExtensionSignalEvent>,
}

/// Request payload for invoking any extension Control Plane RPC (`<namespace>.<action>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionControlCallInput {
    /// Target Control Plane namespace (e.g. `"memory"`, `"scheduler"`, `"todo"`).
    pub namespace: String,
    /// Target action suffix within `namespace` (e.g. `"search"`, `"list"`).
    pub action: String,
    /// Serialized JSON object payload (`"{}"` when empty).
    pub payload_json: String,
}

/// Response payload returned by [`ExtensionControlCallInput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionControlCallOutput {
    /// Full Control Plane operation invoked (`"<namespace>.<action>"`).
    pub op: String,
    /// Serialized JSON response payload returned by `oms`.
    pub payload_json: String,
}

/// Request payload for patching an extension's host-managed declarative config (`ext.config.patch`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionConfigPatchInput {
    /// Target mounted `ExtensionId`.
    pub id: String,
    /// Serialized JSON object mapping field keys to new values (`"{}"` when none).
    pub set_json: String,
    /// Field keys to unset/clear back to default.
    #[serde(default)]
    pub unset: Vec<String>,
}

impl fmt::Debug for ExtensionConfigPatchInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionConfigPatchInput")
            .field("id", &self.id)
            .field("set_json", &"[REDACTED]")
            .field("unset", &self.unset)
            .finish()
    }
}

/// Request payload for enabling or disabling a supervised extension (`ext.enable` / `ext.disable`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionToggleInput {
    /// Target mounted `ExtensionId`.
    pub id: String,
    /// `true` to enable (`ext.enable`), `false` to disable (`ext.disable`).
    pub enabled: bool,
}

/// Request payload for minting a short-lived inline presigned URL for an extension-uploaded blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPresignBlobInput {
    /// Content-addressed `BlobId` returned by an extension Control RPC (e.g. `embodied.body.sense`).
    pub blob_id: String,
}

/// Short-lived inline presigned download URL returned for an extension-owned blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPresignBlobOutput {
    /// Canonical `BlobId`.
    pub blob_id: String,
    /// Full server URL carrying a short-lived `?ticket=` query token.
    pub presigned_url: String,
    /// Server-reported expiration timestamp (Unix ms).
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}

/// Result returned when starting a one-shot local `127.0.0.1` loopback OAuth 2.1 callback listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OAuthLoopbackStart {
    /// Ephemeral single-use loopback flow identifier.
    pub flow_id: String,
    /// Bound local callback URI (`http://127.0.0.1:<port>/callback`) passed to `*.auth.begin`.
    pub redirect_uri: String,
}

/// Captured browser redirect callback returned by a local `127.0.0.1` loopback OAuth listener.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct OAuthLoopbackCallback {
    /// Full redirected callback URL including query parameters (`code`, `state`, optional `iss`).
    pub callback_url: String,
}

impl fmt::Debug for OAuthLoopbackCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthLoopbackCallback")
            .field("callback_url", &"[REDACTED]")
            .finish()
    }
}
