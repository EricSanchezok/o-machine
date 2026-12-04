// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed host extension management RPC wrappers (`ext.*`) on [`OMachineClient`].

use proto::{
    BlobId, ExtensionDetail, ExtensionInstallResult, ExtensionRemoveResult, ExtensionSummary, Value,
};
use serde_json::json;

use super::OMachineClient;
use crate::error::{GatewayError, Result};

impl OMachineClient {
    /// Lists all installed host-supervised extensions (`"ext.list"`).
    pub async fn list_extensions(&self) -> Result<Vec<ExtensionSummary>> {
        let payload = self.control_ok("ext.list", json!({})).await?;
        decode_field("ext.list", payload, "extensions")
    }

    /// Inspects full manifest, permission boundary, and stderr tail for an extension (`"ext.get"`).
    pub async fn get_extension(&self, id: &str) -> Result<ExtensionDetail> {
        let payload = self.control_ok("ext.get", json!({ "id": id })).await?;
        decode_field("ext.get", payload, "extension")
    }

    /// Installs or replaces a host-supervised extension from an uploaded `.tar.gz` blob (`"ext.install"`).
    pub async fn install_extension(
        &self,
        blob_id: &BlobId,
        enable: bool,
        replace: bool,
    ) -> Result<ExtensionInstallResult> {
        let payload = self
            .control_ok(
                "ext.install",
                json!({
                    "blob_id": blob_id,
                    "enable": enable,
                    "replace": replace,
                }),
            )
            .await?;
        decode_value("ext.install", payload)
    }

    /// Stops, uninstalls, and deterministically wipes an extension's bundle, state, slots, and secrets (`"ext.remove"`).
    pub async fn remove_extension(&self, id: &str) -> Result<ExtensionRemoveResult> {
        let payload = self.control_ok("ext.remove", json!({ "id": id })).await?;
        decode_value("ext.remove", payload)
    }

    /// Enables an installed extension and spawns its supervised process (`"ext.enable"`).
    pub async fn enable_extension(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.control_ok("ext.enable", json!({ "id": id })).await?;
        decode_field("ext.enable", payload, "extension")
    }

    /// Disables an installed extension and stops its process without deleting config or secrets (`"ext.disable"`).
    pub async fn disable_extension(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.control_ok("ext.disable", json!({ "id": id })).await?;
        decode_field("ext.disable", payload, "extension")
    }

    /// Restarts an enabled extension, resetting crash backoff and minting a fresh ephemeral token (`"ext.reload"`).
    pub async fn reload_extension(&self, id: &str) -> Result<ExtensionSummary> {
        let payload = self.control_ok("ext.reload", json!({ "id": id })).await?;
        decode_field("ext.reload", payload, "extension")
    }
}

fn decode_value<T: serde::de::DeserializeOwned>(op: &str, value: Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode {op} response failed: {err}")))
}

fn decode_field<T: serde::de::DeserializeOwned>(
    op: &str,
    mut payload: Value,
    field: &str,
) -> Result<T> {
    let inner = payload
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or_else(|| GatewayError::Codec(format!("{op} response missing '{field}'")))?;
    decode_value(op, inner)
}
