// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hot configuration (`config.*`) and runtime inventory (`model.*`, `capability.*`, `hook.*`)
//! domain sub-clients.

use proto::control::{
    CapabilitySnapshot, ControlListRequest, ControlListScope, ControlServiceSummary, ModelSnapshot,
};
use proto::hook::HookSummary;
use proto::runtime::{RuntimeConfigPatch, RuntimeConfigView};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for hot-reloadable configuration RPCs (`config.*`).
#[derive(Debug, Clone, Copy)]
pub struct ConfigApi<'a>(pub(super) &'a OMachineClient);

impl ConfigApi<'_> {
    /// Fetches the active hot-reloadable runtime configuration (`"config.get"`).
    pub async fn get(&self) -> Result<RuntimeConfigView> {
        let payload = self.0.control_ok("config.get", json!({})).await?;
        decode_field("config.get", payload, "config")
    }

    /// Applies a partial hot-reloadable runtime configuration patch (`"config.patch"`).
    pub async fn patch(&self, patch: &RuntimeConfigPatch) -> Result<RuntimeConfigView> {
        let req = serde_json::to_value(patch).map_err(|err| {
            GatewayError::Codec(format!("serialize RuntimeConfigPatch failed: {err}"))
        })?;
        let payload = self.0.control_ok("config.patch", req).await?;
        decode_field("config.patch", payload, "config")
    }
}

/// Zero-cost borrowed sub-client for runtime inventory RPCs (`model.*`, `capability.*`, `hook.*`).
#[derive(Debug, Clone, Copy)]
pub struct RuntimeApi<'a>(pub(super) &'a OMachineClient);

impl RuntimeApi<'_> {
    /// Lists configured models and logical route aliases exposed by the server's `Oracle` (`"model.list"`).
    pub async fn models(&self) -> Result<ModelSnapshot> {
        let payload = self.0.control_ok("model.list", json!({})).await?;
        decode_value("model.list", payload)
    }

    /// Lists online capabilities and Stage-1 Foreground group claims (`"capability.list"`).
    pub async fn capabilities(&self) -> Result<CapabilitySnapshot> {
        let payload = self.0.control_ok("capability.list", json!({})).await?;
        decode_value("capability.list", payload)
    }

    /// Lists all Control Plane services and declared action schemas (`"control.list"`).
    pub async fn controls(&self) -> Result<Vec<ControlServiceSummary>> {
        self.controls_filtered(ControlListScope::All, None).await
    }

    /// Lists Control Plane services filtered by `scope` (`all`/`kernel`/`extensions`) and optional
    /// `namespace` (`"control.list"`).
    pub async fn controls_filtered(
        &self,
        scope: ControlListScope,
        namespace: Option<&str>,
    ) -> Result<Vec<ControlServiceSummary>> {
        let req = ControlListRequest {
            scope,
            namespace: namespace.map(str::to_owned),
        };
        let body = serde_json::to_value(&req).map_err(|err| {
            GatewayError::Codec(format!("serialize ControlListRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("control.list", body).await?;
        decode_field("control.list", payload, "services")
    }

    /// Lists mounted synchronous boundary hooks in deterministic execution order (`"hook.list"`).
    pub async fn hooks(&self) -> Result<Vec<HookSummary>> {
        let payload = self.0.control_ok("hook.list", json!({})).await?;
        decode_field("hook.list", payload, "hooks")
    }
}
