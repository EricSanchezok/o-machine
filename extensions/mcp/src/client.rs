// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed Control Plane client extension trait ([`McpControlClient`]) for
//! `sdk::OMachineClient`, sharing exact [`crate::contract`] DTOs with the server host.

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    McpAuthBeginRequest, McpAuthBeginResult, McpAuthCompleteRequest, McpAuthCompleteResult,
    McpConfigTestReport, McpDeleteResult, McpExportRequest, McpExportResponse, McpPutResult,
    McpRevokeAuthResult, McpSecretUpdate, McpServerDetail, McpServerPatchRequest, McpServerSpec,
    McpServerSummary, McpStatusReport,
};

/// Typed `mcp.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait McpControlClient {
    /// Returns fleet-wide MCP server counts, global defaults, and actionable alerts (`"mcp.status"`).
    async fn mcp_status(&self) -> sdk::Result<McpStatusReport>;

    /// Probes host `StateStore` / `SecretStore` reachability and summarizes fleet readiness (`"mcp.test_config"`).
    async fn mcp_test_config(&self) -> sdk::Result<McpConfigTestReport>;

    /// Lists all configured MCP servers and their live runtime status (`"mcp.list"`).
    async fn mcp_list(&self) -> sdk::Result<Vec<McpServerSummary>>;

    /// Fetches full redacted details, discovered tools, and stderr tail for `name` (`"mcp.get"`).
    async fn mcp_get(&self, name: &str) -> sdk::Result<McpServerDetail>;

    /// Creates or hot-updates an MCP server definition + optional `0600` secrets (`"mcp.put"`).
    async fn mcp_put(
        &self,
        spec: &McpServerSpec,
        secrets: &McpSecretUpdate,
    ) -> sdk::Result<McpPutResult>;

    /// Partially updates an existing MCP server spec and/or host `0600` secrets (`"mcp.patch"`).
    async fn mcp_patch(&self, req: &McpServerPatchRequest) -> sdk::Result<McpServerSummary>;

    /// Exports strictly redacted MCP server definitions (`"mcp.export"`).
    async fn mcp_export(&self, req: &McpExportRequest) -> sdk::Result<McpExportResponse>;

    /// Stops, unregisters, and permanently deletes an MCP server and its credentials (`"mcp.delete"`).
    async fn mcp_delete(&self, name: &str) -> sdk::Result<McpDeleteResult>;

    /// Hot-enables or disables an MCP server without deleting its config or OAuth tokens (`"mcp.set_enabled"`).
    async fn mcp_set_enabled(&self, name: &str, enabled: bool) -> sdk::Result<McpServerSummary>;

    /// Resets circuit-breaker state and triggers immediate reconnect + tool refresh (`"mcp.reconnect"`).
    async fn mcp_reconnect(&self, name: &str) -> sdk::Result<McpServerSummary>;

    /// Accepts a drifted upstream tool manifest hash and remounts tools (`"mcp.pin_accept"`).
    async fn mcp_pin_accept(&self, name: &str) -> sdk::Result<McpServerSummary>;

    /// Starts a headless OAuth 2.1 PKCE authorization flow on the server (`"mcp.auth.begin"`).
    async fn mcp_auth_begin(&self, req: &McpAuthBeginRequest) -> sdk::Result<McpAuthBeginResult>;

    /// Completes a pending OAuth 2.1 flow with the redirected callback URL (`"mcp.auth.complete"`).
    async fn mcp_auth_complete(
        &self,
        req: &McpAuthCompleteRequest,
    ) -> sdk::Result<McpAuthCompleteResult>;

    /// Clears stored `0600` OAuth tokens and disconnects the server into `NeedsAuth` (`"mcp.auth.revoke"`).
    async fn mcp_auth_revoke(&self, name: &str) -> sdk::Result<McpRevokeAuthResult>;
}

impl McpControlClient for OMachineClient {
    async fn mcp_status(&self) -> sdk::Result<McpStatusReport> {
        let payload = self.control_ok("mcp.status", json!({})).await?;
        decode_value("mcp.status", payload)
    }

    async fn mcp_test_config(&self) -> sdk::Result<McpConfigTestReport> {
        let payload = self.control_ok("mcp.test_config", json!({})).await?;
        decode_value("mcp.test_config", payload)
    }

    async fn mcp_list(&self) -> sdk::Result<Vec<McpServerSummary>> {
        let payload = self.control_ok("mcp.list", json!({})).await?;
        decode_field("mcp.list", payload, "servers")
    }

    async fn mcp_get(&self, name: &str) -> sdk::Result<McpServerDetail> {
        let payload = self.control_ok("mcp.get", json!({ "name": name })).await?;
        decode_field("mcp.get", payload, "server")
    }

    async fn mcp_put(
        &self,
        spec: &McpServerSpec,
        secrets: &McpSecretUpdate,
    ) -> sdk::Result<McpPutResult> {
        let body = json!({
            "spec": spec,
            "secrets": secrets,
        });
        let payload = self.control_ok("mcp.put", body).await?;
        decode_value("mcp.put", payload)
    }

    async fn mcp_patch(&self, req: &McpServerPatchRequest) -> sdk::Result<McpServerSummary> {
        let body = serde_json::to_value(req)
            .map_err(|err| GatewayError::Codec(format!("serialize mcp.patch failed: {err}")))?;
        let payload = self.control_ok("mcp.patch", body).await?;
        decode_field("mcp.patch", payload, "server")
    }

    async fn mcp_export(&self, req: &McpExportRequest) -> sdk::Result<McpExportResponse> {
        let body = serde_json::to_value(req)
            .map_err(|err| GatewayError::Codec(format!("serialize mcp.export failed: {err}")))?;
        let payload = self.control_ok("mcp.export", body).await?;
        decode_value("mcp.export", payload)
    }

    async fn mcp_delete(&self, name: &str) -> sdk::Result<McpDeleteResult> {
        let payload = self
            .control_ok("mcp.delete", json!({ "name": name }))
            .await?;
        decode_value("mcp.delete", payload)
    }

    async fn mcp_set_enabled(&self, name: &str, enabled: bool) -> sdk::Result<McpServerSummary> {
        let payload = self
            .control_ok(
                "mcp.set_enabled",
                json!({ "name": name, "enabled": enabled }),
            )
            .await?;
        decode_field("mcp.set_enabled", payload, "server")
    }

    async fn mcp_reconnect(&self, name: &str) -> sdk::Result<McpServerSummary> {
        let payload = self
            .control_ok("mcp.reconnect", json!({ "name": name }))
            .await?;
        decode_field("mcp.reconnect", payload, "server")
    }

    async fn mcp_pin_accept(&self, name: &str) -> sdk::Result<McpServerSummary> {
        let payload = self
            .control_ok("mcp.pin_accept", json!({ "name": name }))
            .await?;
        decode_field("mcp.pin_accept", payload, "server")
    }

    async fn mcp_auth_begin(&self, req: &McpAuthBeginRequest) -> sdk::Result<McpAuthBeginResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize mcp.auth.begin failed: {err}"))
        })?;
        let payload = self.control_ok("mcp.auth.begin", body).await?;
        decode_value("mcp.auth.begin", payload)
    }

    async fn mcp_auth_complete(
        &self,
        req: &McpAuthCompleteRequest,
    ) -> sdk::Result<McpAuthCompleteResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize mcp.auth.complete failed: {err}"))
        })?;
        let payload = self.control_ok("mcp.auth.complete", body).await?;
        decode_value("mcp.auth.complete", payload)
    }

    async fn mcp_auth_revoke(&self, name: &str) -> sdk::Result<McpRevokeAuthResult> {
        let payload = self
            .control_ok("mcp.auth.revoke", json!({ "name": name }))
            .await?;
        decode_value("mcp.auth.revoke", payload)
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}

fn decode_field<T: DeserializeOwned>(op: &str, mut value: Value, field: &str) -> sdk::Result<T> {
    let field_val = value
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or_else(|| {
            GatewayError::Codec(format!("'{op}' response missing required field '{field}'"))
        })?;
    decode_value(op, field_val)
}
