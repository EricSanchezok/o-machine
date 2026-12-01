// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal capability declaration and invocation contracts.

use serde::{Deserialize, Serialize};

use crate::Value;
use crate::id::SourceId;

/// Disposition policy when an in-flight capability execution is interrupted or cancelled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptPolicy {
    /// Propagate cancellation immediately and abort execution.
    #[default]
    Cancel,
    /// Detach long-running external execution without aborting the remote process.
    Detach,
    /// Run critical execution to completion before honoring non-fatal cancellation.
    Atomic,
}

/// Declarative specification of a local or remote capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySpec {
    /// Canonical capability name (e.g. `"shell"`, `"dispatch"`, `"read_blob"`).
    pub name: String,
    /// Human- and model-readable capability description.
    pub description: String,
    /// JSON Schema describing expected `args`.
    pub params_schema: Value,
    /// Owning scope (`None` for cloud-global capabilities; injected by `Gateway` for remote nodes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SourceId>,
    /// Local mutual-exclusion lock keys or argument templates (`empty` means lock-free concurrency).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<String>,
    /// Cancellation handling policy during active execution.
    #[serde(default)]
    pub interrupt_policy: InterruptPolicy,
}

/// Structured capability invocation emitted by a model turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityCall {
    /// Correlation identifier pairing this call with its `CapabilityResult`.
    pub call_id: String,
    /// Target capability name matching `CapabilitySpec::name`.
    pub name: String,
    /// Optional target execution scope for cross-device addressing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SourceId>,
    /// Structured JSON arguments validated against `CapabilitySpec::params_schema`.
    pub args: Value,
}
