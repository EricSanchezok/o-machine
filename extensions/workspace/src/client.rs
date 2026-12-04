// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `workspace.*` Control Plane extension trait for [`sdk::OMachineClient`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CTRL_KILL, CTRL_PROCS, CTRL_STATUS, WORKSPACE_CONTROL_NAMESPACE, WorkspaceKillReport,
    WorkspaceProcsReport, WorkspaceStatusReport,
};

/// Typed `workspace.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait WorkspaceControlClient {
    /// Fetches live sandbox status, mounts, and process totals (`"workspace.status"`).
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport>;

    /// Lists active and retained processes across mounts or for one `group` (`"workspace.procs"`).
    async fn workspace_procs(&self, group: Option<&str>) -> sdk::Result<WorkspaceProcsReport>;

    /// Terminates one process (`proc_id`) or all running processes (`all = true`) (`"workspace.kill"`).
    async fn workspace_kill(
        &self,
        group: Option<&str>,
        proc_id: Option<&str>,
        all: bool,
    ) -> sdk::Result<WorkspaceKillReport>;
}

impl WorkspaceControlClient for OMachineClient {
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CTRL_STATUS}");
        let payload = self.control_ok(&op, json!({})).await?;
        decode_value(&op, payload)
    }

    async fn workspace_procs(&self, group: Option<&str>) -> sdk::Result<WorkspaceProcsReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CTRL_PROCS}");
        let body = group.map_or_else(|| json!({}), |g| json!({ "group": g }));
        let payload = self.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }

    async fn workspace_kill(
        &self,
        group: Option<&str>,
        proc_id: Option<&str>,
        all: bool,
    ) -> sdk::Result<WorkspaceKillReport> {
        let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{CTRL_KILL}");
        let body = json!({
            "group": group,
            "proc_id": proc_id,
            "all": all,
        });
        let payload = self.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
