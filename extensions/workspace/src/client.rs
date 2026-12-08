// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `workspace.*` Control Plane extension trait for [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::WorkspaceManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_FS_EXPORT_BLOB, CONTROL_FS_LIST, CONTROL_FS_READ, CONTROL_KILL, CONTROL_PROC_GET,
    CONTROL_PROC_INPUT, CONTROL_PROC_LOGS, CONTROL_PROCS, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfigTestReport, WorkspaceFsExportBlobRequest,
    WorkspaceFsExportBlobResponse, WorkspaceFsListRequest, WorkspaceFsListResponse,
    WorkspaceFsReadRequest, WorkspaceFsReadResponse, WorkspaceKillReport, WorkspaceKillRequest,
    WorkspaceProcDetail, WorkspaceProcGetRequest, WorkspaceProcInputRequest,
    WorkspaceProcInputResponse, WorkspaceProcLogsRequest, WorkspaceProcLogsResponse,
    WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceStatusReport,
};

/// Typed `workspace.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait WorkspaceControlClient {
    /// Fetches live workspace mounts, environment probes, sandbox posture, and process counts (`"workspace.status"`).
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport>;

    /// Invokes workspace configuration, mount, and sandbox health diagnostics (`"workspace.test_config"`).
    async fn workspace_test_config(&self) -> sdk::Result<WorkspaceConfigTestReport>;

    /// Lists active and retained processes matching `req` (`"workspace.procs"`).
    async fn workspace_procs(
        &self,
        req: &WorkspaceProcsRequest,
    ) -> sdk::Result<WorkspaceProcsReport>;

    /// Fetches full details and optional trailing output preview for one process (`"workspace.proc.get"`).
    async fn workspace_proc_get(
        &self,
        req: &WorkspaceProcGetRequest,
    ) -> sdk::Result<WorkspaceProcDetail>;

    /// Reads bounded process output logs non-destructively (`"workspace.proc.logs"`).
    async fn workspace_proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
    ) -> sdk::Result<WorkspaceProcLogsResponse>;

    /// Writes operator stdin bytes and/or closes stdin on a running process (`"workspace.proc.input"`).
    async fn workspace_proc_input(
        &self,
        req: &WorkspaceProcInputRequest,
    ) -> sdk::Result<WorkspaceProcInputResponse>;

    /// Terminates matching running workspace processes (`"workspace.kill"`).
    async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport>;

    /// Lists entries inside a confined workspace directory (`"workspace.fs.list"`).
    async fn workspace_fs_list(
        &self,
        req: &WorkspaceFsListRequest,
    ) -> sdk::Result<WorkspaceFsListResponse>;

    /// Reads a bounded UTF-8 text preview slice of a confined workspace file (`"workspace.fs.read"`).
    async fn workspace_fs_read(
        &self,
        req: &WorkspaceFsReadRequest,
    ) -> sdk::Result<WorkspaceFsReadResponse>;

    /// Exports a confined workspace file into `BlobStore` (`"workspace.fs.export_blob"`).
    async fn workspace_fs_export_blob(
        &self,
        req: &WorkspaceFsExportBlobRequest,
    ) -> sdk::Result<WorkspaceFsExportBlobResponse>;
}

impl WorkspaceControlClient for OMachineClient {
    async fn workspace_status(&self) -> sdk::Result<WorkspaceStatusReport> {
        call_control(self, CONTROL_STATUS, json!({})).await
    }

    async fn workspace_test_config(&self) -> sdk::Result<WorkspaceConfigTestReport> {
        call_control(self, CONTROL_TEST_CONFIG, json!({})).await
    }

    async fn workspace_procs(
        &self,
        req: &WorkspaceProcsRequest,
    ) -> sdk::Result<WorkspaceProcsReport> {
        call_control_req(self, CONTROL_PROCS, req).await
    }

    async fn workspace_proc_get(
        &self,
        req: &WorkspaceProcGetRequest,
    ) -> sdk::Result<WorkspaceProcDetail> {
        call_control_req(self, CONTROL_PROC_GET, req).await
    }

    async fn workspace_proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
    ) -> sdk::Result<WorkspaceProcLogsResponse> {
        call_control_req(self, CONTROL_PROC_LOGS, req).await
    }

    async fn workspace_proc_input(
        &self,
        req: &WorkspaceProcInputRequest,
    ) -> sdk::Result<WorkspaceProcInputResponse> {
        call_control_req(self, CONTROL_PROC_INPUT, req).await
    }

    async fn workspace_kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport> {
        call_control_req(self, CONTROL_KILL, req).await
    }

    async fn workspace_fs_list(
        &self,
        req: &WorkspaceFsListRequest,
    ) -> sdk::Result<WorkspaceFsListResponse> {
        call_control_req(self, CONTROL_FS_LIST, req).await
    }

    async fn workspace_fs_read(
        &self,
        req: &WorkspaceFsReadRequest,
    ) -> sdk::Result<WorkspaceFsReadResponse> {
        call_control_req(self, CONTROL_FS_READ, req).await
    }

    async fn workspace_fs_export_blob(
        &self,
        req: &WorkspaceFsExportBlobRequest,
    ) -> sdk::Result<WorkspaceFsExportBlobResponse> {
        call_control_req(self, CONTROL_FS_EXPORT_BLOB, req).await
    }
}

async fn call_control<T: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    body: Value,
) -> sdk::Result<T> {
    let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, body).await?;
    serde_json::from_value(payload)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}

async fn call_control_req<Req: Serialize, Res: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Res> {
    let op = format!("{WORKSPACE_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    call_control(client, action, body).await
}
