// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `<namespace>.*` Control Plane client handle backed by [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::WorkspaceManager`].

use proto::Value;
use proto::permissions::is_valid_control_namespace;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_FS_EXPORT_BLOB, CONTROL_FS_LIST, CONTROL_FS_READ, CONTROL_KILL, CONTROL_PROC_GET,
    CONTROL_PROC_INPUT, CONTROL_PROC_LOGS, CONTROL_PROCS, CONTROL_STATUS, CONTROL_TEST_CONFIG,
    CONTROL_WORKSPACE_LIST, CONTROL_WORKSPACE_REMOVE, CONTROL_WORKSPACE_UPSERT,
    DEFAULT_WORKSPACE_CONTROL_NAMESPACE, WorkspaceConfigTestReport, WorkspaceFsExportBlobRequest,
    WorkspaceFsExportBlobResponse, WorkspaceFsListRequest, WorkspaceFsListResponse,
    WorkspaceFsReadRequest, WorkspaceFsReadResponse, WorkspaceKillReport, WorkspaceKillRequest,
    WorkspaceListRequest, WorkspaceListResponse, WorkspaceProcDetail, WorkspaceProcGetRequest,
    WorkspaceProcInputRequest, WorkspaceProcInputResponse, WorkspaceProcLogsRequest,
    WorkspaceProcLogsResponse, WorkspaceProcsReport, WorkspaceProcsRequest, WorkspaceRemoveRequest,
    WorkspaceRemoveResponse, WorkspaceStatusReport, WorkspaceUpsertRequest,
    WorkspaceUpsertResponse,
};

/// Borrowed typed Control Plane client targeting a single workspace extension namespace (e.g.
/// `"workspace"` or `"workspace-macbook"`).
#[derive(Debug, Clone)]
pub struct WorkspaceControlClient<'a> {
    client: &'a OMachineClient,
    namespace: String,
}

impl<'a> WorkspaceControlClient<'a> {
    /// Creates a typed client targeting an explicit workspace Control Plane `namespace`,
    /// validating syntax and non-reservedness before issuing RPCs.
    pub fn new(client: &'a OMachineClient, namespace: impl Into<String>) -> sdk::Result<Self> {
        let raw = namespace.into();
        let trimmed = raw.trim();
        if !is_valid_control_namespace(trimmed) {
            return Err(GatewayError::InvalidArgument(format!(
                "invalid workspace control namespace '{raw}' (must be valid kebab-case and not reserved by the kernel)"
            )));
        }
        Ok(Self {
            client,
            namespace: trimmed.to_owned(),
        })
    }

    /// Creates a typed client targeting [`DEFAULT_WORKSPACE_CONTROL_NAMESPACE`] (`"workspace"`).
    #[must_use]
    pub fn default_namespace(client: &'a OMachineClient) -> Self {
        Self {
            client,
            namespace: DEFAULT_WORKSPACE_CONTROL_NAMESPACE.to_owned(),
        }
    }

    /// Returns the Control Plane namespace targeted by this handle.
    #[inline]
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Returns the underlying [`OMachineClient`] (e.g. for blob downloads after `fs_export_blob`).
    #[inline]
    #[must_use]
    pub const fn client(&self) -> &'a OMachineClient {
        self.client
    }

    /// Fetches live logical workspaces, environment probes, sandbox posture, and process counts (`"<ns>.status"`).
    pub async fn status(&self) -> sdk::Result<WorkspaceStatusReport> {
        self.call_control(CONTROL_STATUS, json!({})).await
    }

    /// Invokes workspace configuration, directory health, and sandbox diagnostics (`"<ns>.test_config"`).
    pub async fn test_config(&self) -> sdk::Result<WorkspaceConfigTestReport> {
        self.call_control(CONTROL_TEST_CONFIG, json!({})).await
    }

    /// Lists all logical workspaces on this node or fetches one by `workspace_id` (`"<ns>.workspace.list"`).
    pub async fn workspace_list(
        &self,
        req: &WorkspaceListRequest,
    ) -> sdk::Result<WorkspaceListResponse> {
        self.call_control_req(CONTROL_WORKSPACE_LIST, req).await
    }

    /// Hot-registers or updates a logical workspace and persists it to cloud `StateStore` (`"<ns>.workspace.upsert"`).
    pub async fn workspace_upsert(
        &self,
        req: &WorkspaceUpsertRequest,
    ) -> sdk::Result<WorkspaceUpsertResponse> {
        self.call_control_req(CONTROL_WORKSPACE_UPSERT, req).await
    }

    /// Removes a non-default logical workspace (`"<ns>.workspace.remove"`).
    pub async fn workspace_remove(
        &self,
        req: &WorkspaceRemoveRequest,
    ) -> sdk::Result<WorkspaceRemoveResponse> {
        self.call_control_req(CONTROL_WORKSPACE_REMOVE, req).await
    }

    /// Lists active and retained processes matching `req` (`"<ns>.procs"`).
    pub async fn procs(&self, req: &WorkspaceProcsRequest) -> sdk::Result<WorkspaceProcsReport> {
        self.call_control_req(CONTROL_PROCS, req).await
    }

    /// Fetches full details and optional trailing output preview for one process (`"<ns>.proc.get"`).
    pub async fn proc_get(
        &self,
        req: &WorkspaceProcGetRequest,
    ) -> sdk::Result<WorkspaceProcDetail> {
        self.call_control_req(CONTROL_PROC_GET, req).await
    }

    /// Reads bounded process output logs non-destructively (`"<ns>.proc.logs"`).
    pub async fn proc_logs(
        &self,
        req: &WorkspaceProcLogsRequest,
    ) -> sdk::Result<WorkspaceProcLogsResponse> {
        self.call_control_req(CONTROL_PROC_LOGS, req).await
    }

    /// Writes operator stdin bytes and/or closes stdin on a running process (`"<ns>.proc.input"`).
    pub async fn proc_input(
        &self,
        req: &WorkspaceProcInputRequest,
    ) -> sdk::Result<WorkspaceProcInputResponse> {
        self.call_control_req(CONTROL_PROC_INPUT, req).await
    }

    /// Terminates matching running workspace processes (`"<ns>.kill"`).
    pub async fn kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport> {
        self.call_control_req(CONTROL_KILL, req).await
    }

    /// Lists entries inside a confined logical workspace directory (`"<ns>.fs.list"`).
    pub async fn fs_list(
        &self,
        req: &WorkspaceFsListRequest,
    ) -> sdk::Result<WorkspaceFsListResponse> {
        self.call_control_req(CONTROL_FS_LIST, req).await
    }

    /// Reads a bounded UTF-8 text preview slice of a confined workspace file (`"<ns>.fs.read"`).
    pub async fn fs_read(
        &self,
        req: &WorkspaceFsReadRequest,
    ) -> sdk::Result<WorkspaceFsReadResponse> {
        self.call_control_req(CONTROL_FS_READ, req).await
    }

    /// Exports a confined workspace file into `BlobStore` (`"<ns>.fs.export_blob"`).
    pub async fn fs_export_blob(
        &self,
        req: &WorkspaceFsExportBlobRequest,
    ) -> sdk::Result<WorkspaceFsExportBlobResponse> {
        self.call_control_req(CONTROL_FS_EXPORT_BLOB, req).await
    }

    async fn call_control<T: DeserializeOwned>(&self, action: &str, body: Value) -> sdk::Result<T> {
        let op = format!("{}.{action}", self.namespace);
        let payload = self.client.control_ok(&op, body).await?;
        serde_json::from_value(payload)
            .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
    }

    async fn call_control_req<Req: Serialize, Res: DeserializeOwned>(
        &self,
        action: &str,
        req: &Req,
    ) -> sdk::Result<Res> {
        let op = format!("{}.{action}", self.namespace);
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        self.call_control(action, body).await
    }
}
