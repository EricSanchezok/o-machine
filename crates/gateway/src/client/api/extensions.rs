// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ext.{list,get,install,remove,enable,disable,reload}` host extension lifecycle sub-client.

use proto::{
    ExtensionDetail, ExtensionInstallRequest, ExtensionInstallResult, ExtensionRemoveResult,
    ExtensionSummary,
};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for host-supervised extension RPCs (`ext.*`).
#[derive(Debug, Clone, Copy)]
pub struct ExtensionsApi<'a>(pub(super) &'a OMachineClient);

impl ExtensionsApi<'_> {
    /// Lists all installed host-supervised extensions (`"ext.list"`).
    pub async fn list(&self) -> Result<Vec<ExtensionSummary>> {
        let payload = self.0.control_ok("ext.list", json!({})).await?;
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
}
