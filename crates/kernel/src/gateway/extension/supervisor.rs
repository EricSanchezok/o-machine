// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-data optional host port ([`ExtensionSupervisor`]) connecting `crates/kernel::gateway`'s
//! built-in `ext.*` directory to a local OS process/bundle host (e.g. `apps/server::ExtensionHost`),
//! plus persisted handshake metadata (`StoredExtensionPeer`) for external and remote extensions.

use async_trait::async_trait;
use proto::{
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSnapshot,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionDetail, ExtensionId,
    ExtensionInstallRequest, ExtensionInstallResult, ExtensionRemoveResult, ExtensionSummary,
};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::gateway::control::ControlContext;

/// Canonical `StateStore` prefix persisting latest non-sensitive Extension Plane handshake
/// metadata (`kernel:ext:peer:<extension_id>`), automatically garbage-collected on `TokenRevoked`.
pub(crate) const EXTENSION_PEER_STATE_PREFIX: &str = "kernel:ext:peer:";

/// Constructs the authoritative `StateStore` key for `id`'s persisted handshake metadata.
#[inline]
#[must_use]
pub(crate) fn extension_peer_state_key(id: &ExtensionId) -> String {
    format!("{EXTENSION_PEER_STATE_PREFIX}{id}")
}

/// Non-sensitive self-descriptive metadata recorded from an extension's latest `WS /v1/extension`
/// handshake so online and offline peers stay discoverable via `ext.list` / `ext.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredExtensionPeer {
    pub(crate) id: ExtensionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) platform: Option<String>,
    pub(crate) last_seen_at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) control_namespaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) interfaces: Vec<String>,
}

/// Optional host-level extension process & bundle supervision seam mounted onto [`crate::gateway::Gateway`].
///
/// `crates/kernel` stays 100% free of OS process spawning, filesystem bundle unpacking, and
/// archive fetching: `Gateway` natively owns the unified `ext.*` Control Plane namespace (combining
/// supervised entries, `TokenStore` external tokens, and persisted handshake peers) and delegates
/// local bundle/process lifecycle actions to an attached [`ExtensionSupervisor`] via `Weak`.
#[async_trait]
pub trait ExtensionSupervisor: Send + Sync {
    /// Lists live operational summaries for all locally installed host-supervised extensions.
    fn list_supervised(&self) -> Vec<ExtensionSummary>;

    /// Returns detailed manifest, permission, and stderr diagnostics for a locally installed extension.
    fn get_supervised(&self, id: &ExtensionId) -> Option<ExtensionDetail>;

    /// Returns `true` when `id` is currently installed under host supervision.
    fn is_supervised(&self, id: &ExtensionId) -> bool;

    /// Installs or upgrades a host-supervised extension bundle from a blob or HTTPS URL.
    async fn install(&self, req: ExtensionInstallRequest) -> Result<ExtensionInstallResult>;

    /// Stops, uninstalls, and wipes local state/slots/secrets/config of a supervised extension.
    async fn remove(&self, id: &ExtensionId) -> Result<ExtensionRemoveResult>;

    /// Enables (`enabled == true`) or disables (`enabled == false`) a locally installed extension.
    async fn set_enabled(&self, id: &ExtensionId, enabled: bool) -> Result<ExtensionSummary>;

    /// Restarts an enabled locally installed extension with a fresh ephemeral token.
    async fn reload(&self, id: &ExtensionId) -> Result<ExtensionSummary>;

    /// Fetches redacted operator configuration schema, values, secret status, and suggestions.
    async fn config_get(&self, id: &ExtensionId) -> Result<ExtensionConfigView>;

    /// Applies a partial delta patch to an extension's host-managed configuration and secrets.
    async fn config_patch(
        &self,
        req: ExtensionConfigPatchRequest,
    ) -> Result<ExtensionConfigPatchResult>;

    /// Returns the decrypted runtime configuration snapshot exclusively for `id` (`ext.config.self`).
    async fn config_self(&self, id: &ExtensionId) -> Result<ExtensionConfigSnapshot>;

    /// Runs an extension's declared `config.test_action` connectivity probe.
    async fn config_test(
        &self,
        id: &ExtensionId,
        ctx: ControlContext,
    ) -> Result<ExtensionConfigTestResult>;
}
