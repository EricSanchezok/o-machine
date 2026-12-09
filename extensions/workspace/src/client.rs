// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `<namespace>.*` Control Plane client handle backed by [`sdk::OMachineClient`],
//! sharing exact [`crate::contract`] request and response DTOs with [`crate::WorkspaceManager`].

use proto::Value;
use proto::permissions::is_valid_control_namespace;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_KILL, CONTROL_PROCS, CONTROL_STATUS, DEFAULT_WORKSPACE_CONTROL_NAMESPACE,
    WorkspaceKillReport, WorkspaceKillRequest, WorkspaceProcsReport, WorkspaceProcsRequest,
    WorkspaceStatusReport,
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

    /// Creates a typed client targeting the default [`DEFAULT_WORKSPACE_CONTROL_NAMESPACE`]
    /// (`"workspace"`).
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

    /// Fetches live sandbox status, mounts, and process totals (`"<namespace>.status"`).
    pub async fn status(&self) -> sdk::Result<WorkspaceStatusReport> {
        let op = format!("{}.{CONTROL_STATUS}", self.namespace);
        let payload = self.client.control_ok(&op, json!({})).await?;
        decode_value(&op, payload)
    }

    /// Lists active and retained processes matching `req` (`"<namespace>.procs"`).
    pub async fn procs(&self, req: &WorkspaceProcsRequest) -> sdk::Result<WorkspaceProcsReport> {
        let op = format!("{}.{CONTROL_PROCS}", self.namespace);
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        let payload = self.client.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }

    /// Terminates running processes matching `req` (`"<namespace>.kill"`).
    pub async fn kill(&self, req: &WorkspaceKillRequest) -> sdk::Result<WorkspaceKillReport> {
        let op = format!("{}.{CONTROL_KILL}", self.namespace);
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize '{op}' request failed: {err}"))
        })?;
        let payload = self.client.control_ok(&op, body).await?;
        decode_value(&op, payload)
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
