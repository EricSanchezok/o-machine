// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Contracts for Homie's single-track opt-in bundled `oms-ext-workspace` sidecar.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Runtime lifecycle status of Homie's optional bundled `oms-ext-workspace` sidecar.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LocalWorkspaceStatus {
    /// Opt-in toggle is off; pure cloud-client posture.
    #[default]
    Disabled,
    /// Sidecar process is launching and connecting outbound to `oms`.
    Starting,
    /// Sidecar is online and confined strictly to `root_dir` via OS sandbox.
    Running,
    /// Sidecar encountered a missing-binary, minting, or process launch failure.
    Error,
}

/// Snapshot of Homie's optional local workspace sidecar posture.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct LocalWorkspaceState {
    /// Whether the user has opted into local workspace execution.
    pub enabled: bool,
    /// Live sidecar lifecycle state.
    pub status: LocalWorkspaceStatus,
    /// Deterministic dedicated `ExtensionId` (e.g. `ws-homie-mac`) bound to Homie.
    pub extension_id: Option<String>,
    /// User-authorized root directory confined by OS sandbox.
    pub root_dir: Option<String>,
    /// Optional concise error diagnostic when `status == Error`.
    pub last_error: Option<String>,
}

/// Request payload to enable, disable, or retarget Homie's optional local workspace sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceConfigureInput {
    /// Desired enabled state.
    pub enabled: bool,
    /// Optional user-authorized root directory path (defaults to `~/.o-machine-homie/workspace`).
    pub root_dir: Option<String>,
}
