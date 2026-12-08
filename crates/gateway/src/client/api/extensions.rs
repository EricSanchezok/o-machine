// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ext.{list,get,install,remove,enable,disable,reload,config.*}` host extension lifecycle and
//! declarative configuration sub-client.

use proto::{
    ExtensionConfigPatchRequest, ExtensionConfigPatchResult, ExtensionConfigSnapshot,
    ExtensionConfigTestResult, ExtensionConfigView, ExtensionDetail, ExtensionInstallRequest,
    ExtensionInstallResult, ExtensionRemoveResult, ExtensionSummary,
};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for host-supervised extension RPCs (`ext.*`).
#[derive(Debug, Clone, Copy)]
pub struct ExtensionsApi<'a>(pub(super) &'a OMachineClient);

impl ExtensionsApi<'_> {
    /// Lists all supervised and external/remote extensions (`"ext.list"`).
    pub async fn list(&self) -> Result<Vec<ExtensionSummary>> {
        self.list_filtered(None, None).await
    }

    /// Lists extensions optionally filtered by declared Control Plane `interface` family and/or
    /// live `connected` status (`"ext.list"`).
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

    /// Inspects full manifest, permission boundary, and stderr tail for an extension (`"ext.get"`).
    pub async fn get(&self, id: &str) -> Result<ExtensionDetail> {
        let payload = self.0.control_ok("ext.get", json!({ "id": id })).await?;
        decode_field("ext.get", payload, "extension")
    }

    /// Installs or replaces a host-supervised extension from an uploaded `.tar.gz` blob (`"ext.install"`).
    pub async fn install(&self, req: &ExtensionInstallRequest) -> Result<ExtensionInstallResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize ExtensionInstallRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("ext.install", body).await?;
        decode_value("ext.install", payload)
    }

    /// Stops, uninstalls, and deterministically wipes an extension's bundle, state, slots, and secrets (`"ext.remove"`).
    pub async fn remove(&self, id: &str) -> Result<ExtensionRemoveResult> {
        let payload = self.0.control_ok("ext.remove", json!({ "id": id })).await?;
        decode_value("ext.remove", payload)
    }

    /// Enables an installed extension and spawns its supervised process (`"ext.enable"`).
    pub async fn enable(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.0.control_ok("ext.enable", json!({ "id": id })).await?;
        decode_field("ext.enable", payload, "extension")
    }

    /// Disables an installed extension and stops its process without deleting config or secrets (`"ext.disable"`).
    pub async fn disable(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self
            .0
            .control_ok("ext.disable", json!({ "id": id }))
            .await?;
        decode_field("ext.disable", payload, "extension")
    }

    /// Restarts an enabled extension, resetting crash backoff and minting a fresh ephemeral token (`"ext.reload"`).
    pub async fn reload(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.0.control_ok("ext.reload", json!({ "id": id })).await?;
        decode_field("ext.reload", payload, "extension")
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
