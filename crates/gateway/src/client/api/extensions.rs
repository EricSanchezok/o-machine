// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ext.{list,get,install,remove,enable,disable,reload,rollback,graph,lock,trust.*,config.*}`
//! host extension lifecycle, dependency graph, lockfile, trust ring, and declarative configuration
//! sub-client.

use std::time::Duration;

use proto::{
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSnapshot,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionDependencyGraphView, ExtensionDetail,
    ExtensionInstallRequest, ExtensionInstallResult, ExtensionLockfile, ExtensionRemoveResult,
    ExtensionRollbackResult, ExtensionSummary, ExtensionTrustAddRequest, ExtensionTrustStore,
    TrustedKeyRecord,
};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Minimum HTTP deadline for `"ext.install"`, matching the server's 300s remote download
/// budget plus archive extraction, verification, and supervisor startup headroom.
const EXT_INSTALL_MIN_TIMEOUT: Duration = Duration::from_secs(360);

/// Zero-cost borrowed sub-client for host-supervised extension RPCs (`ext.*`).
#[derive(Debug, Clone, Copy)]
pub struct ExtensionsApi<'a>(pub(super) &'a OMachineClient);

impl ExtensionsApi<'_> {
    /// Lists all supervised and external/remote extensions (`"ext.list"`).
    pub async fn list(&self) -> Result<Vec<ExtensionSummary>> {
        self.list_filtered(None, None).await
    }

    /// Lists extensions optionally filtered by versioned Control Plane `interface` filter
    /// (`"realtime"`, `"realtime@1"`, `"realtime@1.2"`) and/or live `connected` status (`"ext.list"`).
    pub async fn list_filtered(
        &self,
        interface: Option<&str>,
        connected: Option<bool>,
    ) -> Result<Vec<ExtensionSummary>> {
        let mut body = serde_json::Map::new();
        if let Some(iface) = interface {
            body.insert("interface".to_owned(), json!(iface));
        }
        if let Some(conn) = connected {
            body.insert("connected".to_owned(), json!(conn));
        }
        let payload = self
            .0
            .control_ok("ext.list", proto::Value::Object(body))
            .await?;
        decode_field("ext.list", payload, "extensions")
    }

    /// Inspects full manifest, permission boundary, contracts, and stderr tail (`"ext.get"`).
    pub async fn get(&self, id: &str) -> Result<ExtensionDetail> {
        let payload = self.0.control_ok("ext.get", json!({ "id": id })).await?;
        decode_field("ext.get", payload, "extension")
    }

    /// Installs or replaces a host-supervised extension bundle (`"ext.install"`).
    pub async fn install(&self, req: &ExtensionInstallRequest) -> Result<ExtensionInstallResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize ExtensionInstallRequest failed: {err}"))
        })?;
        let timeout = self.0.config.request_timeout.max(EXT_INSTALL_MIN_TIMEOUT);
        let payload = self
            .0
            .control_ok_with_timeout("ext.install", body, timeout)
            .await?;
        decode_value("ext.install", payload)
    }

    /// Stops, uninstalls, and wipes an extension's bundle, state, slots, and secrets (`"ext.remove"`).
    pub async fn remove(&self, id: &str) -> Result<ExtensionRemoveResult> {
        self.remove_with_force(id, false).await
    }

    /// Stops and uninstalls an extension, optionally overriding reverse-dependency protection (`"ext.remove"`).
    pub async fn remove_with_force(&self, id: &str, force: bool) -> Result<ExtensionRemoveResult> {
        let payload = self
            .0
            .control_ok("ext.remove", json!({ "id": id, "force": force }))
            .await?;
        decode_value("ext.remove", payload)
    }

    /// Enables an installed extension and spawns its supervised process (`"ext.enable"`).
    pub async fn enable(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.0.control_ok("ext.enable", json!({ "id": id })).await?;
        decode_field("ext.enable", payload, "extension")
    }

    /// Disables an installed extension and stops its process without deleting config or secrets (`"ext.disable"`).
    pub async fn disable(&self, id: &str) -> Result<ExtensionSummary> {
        self.disable_with_force(id, false).await
    }

    /// Disables an installed extension, optionally overriding reverse-dependency protection (`"ext.disable"`).
    pub async fn disable_with_force(&self, id: &str, force: bool) -> Result<ExtensionSummary> {
        let payload = self
            .0
            .control_ok("ext.disable", json!({ "id": id, "force": force }))
            .await?;
        decode_field("ext.disable", payload, "extension")
    }

    /// Restarts an enabled extension, resetting crash backoff and minting a fresh ephemeral token (`"ext.reload"`).
    pub async fn reload(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.0.control_ok("ext.reload", json!({ "id": id })).await?;
        decode_field("ext.reload", payload, "extension")
    }

    /// Restores a supervised extension's bundle, private `data/`, and `StateStore["ext:<id>:*"]`
    /// from its committed `.last-good/` snapshot (`"ext.rollback"`).
    pub async fn rollback(&self, id: &str, force: bool) -> Result<ExtensionRollbackResult> {
        let payload = self
            .0
            .control_ok("ext.rollback", json!({ "id": id, "force": force }))
            .await?;
        decode_value("ext.rollback", payload)
    }

    /// Inspects the resolved inter-extension dependency graph (`"ext.graph"`).
    pub async fn graph(&self) -> Result<ExtensionDependencyGraphView> {
        let payload = self.0.control_ok("ext.graph", json!({})).await?;
        decode_value("ext.graph", payload)
    }

    /// Exports the host's authoritative reproducible `extensions.lock` snapshot (`"ext.lock"`).
    pub async fn lockfile(&self) -> Result<ExtensionLockfile> {
        let payload = self.0.control_ok("ext.lock", json!({})).await?;
        decode_value("ext.lock", payload)
    }

    /// Lists trusted Ed25519 publisher/registry keys and registry sequence watermarks (`"ext.trust.list"`).
    pub async fn trust_list(&self) -> Result<ExtensionTrustStore> {
        let payload = self.0.control_ok("ext.trust.list", json!({})).await?;
        decode_value("ext.trust.list", payload)
    }

    /// Adds or replaces a trusted Ed25519 publisher/registry key (`"ext.trust.add"`).
    pub async fn trust_add(&self, req: &ExtensionTrustAddRequest) -> Result<TrustedKeyRecord> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize ExtensionTrustAddRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("ext.trust.add", body).await?;
        decode_field("ext.trust.add", payload, "key")
    }

    /// Removes a trusted Ed25519 key by `key_id`, returning `true` when one existed (`"ext.trust.remove"`).
    pub async fn trust_remove(&self, key_id: &str) -> Result<bool> {
        let payload = self
            .0
            .control_ok("ext.trust.remove", json!({ "key_id": key_id }))
            .await?;
        decode_field("ext.trust.remove", payload, "removed")
    }

    /// Monotonically advances the persisted anti-rollback sequence watermark for `registry_url`
    /// (`"ext.trust.watermark"`).
    pub async fn trust_record_watermark(&self, registry_url: &str, sequence: u64) -> Result<u64> {
        let payload = self
            .0
            .control_ok(
                "ext.trust.watermark",
                json!({ "registry_url": registry_url, "sequence": sequence }),
            )
            .await?;
        decode_field("ext.trust.watermark", payload, "sequence")
    }

    /// Fetches the schema, redacted secret status, stored values, missing required fields, and
    /// live suggestion sources for an installed extension (`"ext.config.get"`).
    pub async fn config_get(&self, id: &str) -> Result<ExtensionConfigView> {
        let payload = self
            .0
            .control_ok("ext.config.get", json!({ "id": id }))
            .await?;
        decode_value("ext.config.get", payload)
    }

    /// Atomically applies a Delta Patch (`set` / `unset`) to an extension's host-managed config
    /// and reconciles its runtime lifecycle (`"ext.config.patch"`).
    pub async fn config_patch(
        &self,
        req: &ExtensionConfigPatchRequest,
    ) -> Result<ExtensionConfigPatchResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!(
                "serialize ExtensionConfigPatchRequest failed: {err}"
            ))
        })?;
        let payload = self.0.control_ok("ext.config.patch", body).await?;
        decode_value("ext.config.patch", payload)
    }

    /// Invokes an extension's declared `config.test_action` connectivity probe (`"ext.config.test"`).
    pub async fn config_test(&self, id: &str) -> Result<ExtensionConfigTestResult> {
        let payload = self
            .0
            .control_ok("ext.config.test", json!({ "id": id }))
            .await?;
        decode_value("ext.config.test", payload)
    }

    /// Fetches the calling extension's own resolved config and decrypted secrets (`"ext.config.self"`).
    ///
    /// Strictly authorized for least-privilege extension tokens only; operator tokens are rejected.
    pub async fn self_config(&self) -> Result<ExtensionConfigSnapshot> {
        let payload = self.0.control_ok("ext.config.self", json!({})).await?;
        decode_value("ext.config.self", payload)
    }
}
