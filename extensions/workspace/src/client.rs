// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `workspace.*` Control Plane extension trait for [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::WorkspaceManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_KILL, CONTROL_PROCS, CONTROL_STATUS, WORKSPACE_CONTROL_NAMESPACE, WorkspaceKillReport,
    WorkspaceKillRequest, WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceStatusReport,
};

/// Typed `workspace.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait WorkspaceControlClient {
    /// Fetches live sandbox status, mounts, and process totals (`"workspace.status"`).
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport>;

    /// Lists active and retained processes matching `req` (`"workspace.procs"`).
    async fn workspace_procs(
        &self,
        req: &WorkspaceProcsRequest,
    ) -> sdk::Result<WorkspaceProcsReport>;

    /// Terminates running processes matching `req` (`"workspace.kill"`).
    async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport>;
}

impl WorkspaceControlClient for OMachineClient {
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CONTROL_STATUS}");
        let payload = self.control_ok(&op, json!({})).await?;
        decode_value(&op, payload)
    }

    async fn workspace_procs(
        &self,
        req: &WorkspaceProcsRequest,
    ) -> sdk::Result<WorkspaceProcsReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CONTROL_PROCS}");
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        let payload = self.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }

    async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CONTROL_KILL}");
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        let payload = self.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
