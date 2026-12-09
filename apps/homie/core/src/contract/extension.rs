// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cloud extension visibility and Homie's single-track optional local `oms-ext-workspace`
//! sidecar contracts.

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

/// Summary item for one extension reported by `oms` (`ext.list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionItem {
    /// Local mount `ExtensionId`.
    pub id: String,
    /// Global `PackageId` (e.g. `omachine/memory`).
    pub package_id: String,
    /// Human-readable extension name.
    pub name: String,
    /// Current health state.
    pub health: ExtensionHealth,
    /// Semantic version string.
    pub version: String,
}

/// Runtime status of Homie's optional bundled `oms-ext-workspace` sidecar.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LocalWorkspaceStatus {
    /// Opt-in toggle is off; pure cloud-client posture.
    #[default]
    Disabled,
    /// Sidecar process is starting and connecting outbound to `oms`.
    Starting,
    /// Sidecar is online and confined to the user-selected root directory.
    Running,
    /// Sidecar encountered a launch or connectivity error.
    Error,
}

/// Status and configuration of Homie's opt-in local workspace sidecar.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LocalWorkspaceState {
    /// Whether the user has opted into local workspace execution.
    pub enabled: bool,
    /// Live sidecar lifecycle state.
    pub status: LocalWorkspaceStatus,
    /// Dedicated `ExtensionId` (e.g. `ws-homie-mac`) when enabled.
    pub extension_id: Option<String>,
    /// User-authorized root directory path confined by OS sandbox.
    pub root_dir: Option<String>,
    /// Optional concise error diagnostic when `status == Error`.
    pub last_error: Option<String>,
}

/// Input payload to enable, disable, or retarget Homie's bundled local workspace sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LocalWorkspaceToggleInput {
    /// Desired enabled state.
    pub enabled: bool,
    /// Optional authorized root directory path.
    pub root_dir: Option<String>,
}

/// Combined extensions & local workspace snapshot pushed to `ExtensionsView`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionsSnapshot {
    /// Homie's own optional bundled `oms-ext-workspace` sidecar state.
    pub local_workspace: LocalWorkspaceState,
    /// Cloud and external extensions discovered on the paired `oms` server.
    pub remote_extensions: Vec<ExtensionItem>,
}
