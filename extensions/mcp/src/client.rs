// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed Control Plane client extension trait ([`McpControlClient`]) for
//! `gateway::OMachineClient`, sharing exact [`crate::contract`] DTOs with the server host.

use gateway::{GatewayError, OMachineClient};
use proto::Value;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    McpAuthBeginRequest, McpAuthBeginResult, McpAuthCompleteRequest, McpAuthCompleteResult,
    McpDeleteResult, McpPutResult, McpRevokeAuthResult, McpSecretUpdate, McpServerDetail,
    McpServerSpec, McpServerSummary,
};

/// Typed `mcp.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait McpControlClient {
    /// Lists all configured MCP servers and their live runtime status (`"mcp.list"`).
    async fn mcp_list(&self) -> gateway::Result<Vec<McpServerSummary>>;

    /// Fetches full redacted details, discovered tools, and stderr tail for `name` (`"mcp.get"`).
    async fn mcp_get(&self, name: &str) -> gateway::Result<McpServerDetail>;

    /// Creates or hot-updates an MCP server definition + optional `0600` secrets (`"mcp.put"`).
    async fn mcp_put(
        &self,
        spec: &McpServerSpec,
        secrets: &McpSecretUpdate,
    ) -> gateway::Result<McpPutResult>;

    /// Stops, unregisters, and permanently deletes an MCP server and its credentials (`"mcp.delete"`).
    async fn mcp_delete(&self, name: &str) -> gateway::Result<McpDeleteResult>;

    /// Hot-enables or disables an MCP server without deleting its config or OAuth tokens (`"mcp.set_enabled"`).
    async fn mcp_set_enabled(&self, name: &str, enabled: bool)
    -> gateway::Result<McpServerSummary>;

    /// Resets circuit-breaker state and triggers immediate reconnect + tool refresh (`"mcp.reconnect"`).
    async fn mcp_reconnect(&self, name: &str) -> gateway::Result<McpServerSummary>;

    /// Accepts a drifted upstream tool manifest hash and remounts tools (`"mcp.pin_accept"`).
    async fn mcp_pin_accept(&self, name: &str) -> gateway::Result<McpServerSummary>;

    /// Starts a headless OAuth 2.1 PKCE authorization flow on the server (`"mcp.auth.begin"`).
    async fn mcp_auth_begin(
        &self,
        req: &McpAuthBeginRequest,
    ) -> gateway::Result<McpAuthBeginResult>;

    /// Completes a pending OAuth 2.1 flow with the redirected callback URL (`"mcp.auth.complete"`).
    async fn mcp_auth_complete(
        &self,
        req: &McpAuthCompleteRequest,
    ) -> gateway::Result<McpAuthCompleteResult>;

    /// Clears stored `0600` OAuth tokens and disconnects the server into `NeedsAuth` (`"mcp.auth.revoke"`).
    async fn mcp_auth_revoke(&self, name: &str) -> gateway::Result<McpRevokeAuthResult>;
}

impl McpControlClient for OMachineClient {
    async fn mcp_list(&self) -> gateway::Result<Vec<McpServerSummary>> {
        let payload = self.control_ok("mcp.list", json!({})).await?;
        decode_field("mcp.list", payload, "servers")
    }

    async fn mcp_get(&self, name: &str) -> gateway::Result<McpServerDetail> {
        let payload = self.control_ok("mcp.get", json!({ "name": name })).await?;
        decode_field("mcp.get", payload, "server")
    }

    async fn mcp_put(
        &self,
        spec: &McpServerSpec,
        secrets: &McpSecretUpdate,
    ) -> gateway::Result<McpPutResult> {
        let body = json!({
            "spec": spec,
            "secrets": secrets,
        });
        let payload = self.control_ok("mcp.put", body).await?;
        decode_value("mcp.put", payload)
    }

    async fn mcp_delete(&self, name: &str) -> gateway::Result<McpDeleteResult> {
        let payload = self
            .control_ok("mcp.delete", json!({ "name": name }))
            .await?;
        decode_value("mcp.delete", payload)
    }

    async fn mcp_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> gateway::Result<McpServerSummary> {
        let payload = self
            .control_ok(
                "mcp.set_enabled",
                json!({ "name": name, "enabled": enabled }),
            )
            .await?;
        decode_field("mcp.set_enabled", payload, "server")
    }

    async fn mcp_reconnect(&self, name: &str) -> gateway::Result<McpServerSummary> {
        let payload = self
            .control_ok("mcp.reconnect", json!({ "name": name }))
            .await?;
        decode_field("mcp.reconnect", payload, "server")
    }

    async fn mcp_pin_accept(&self, name: &str) -> gateway::Result<McpServerSummary> {
        let payload = self
            .control_ok("mcp.pin_accept", json!({ "name": name }))
            .await?;
        decode_field("mcp.pin_accept", payload, "server")
    }

    async fn mcp_auth_begin(
        &self,
        req: &McpAuthBeginRequest,
    ) -> gateway::Result<McpAuthBeginResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize mcp.auth.begin failed: {err}"))
        })?;
        let payload = self.control_ok("mcp.auth.begin", body).await?;
        decode_value("mcp.auth.begin", payload)
    }

    async fn mcp_auth_complete(
        &self,
        req: &McpAuthCompleteRequest,
    ) -> gateway::Result<McpAuthCompleteResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize mcp.auth.complete failed: {err}"))
        })?;
        let payload = self.control_ok("mcp.auth.complete", body).await?;
        decode_value("mcp.auth.complete", payload)
    }

    async fn mcp_auth_revoke(&self, name: &str) -> gateway::Result<McpRevokeAuthResult> {
        let payload = self
            .control_ok("mcp.auth.revoke", json!({ "name": name }))
            .await?;
        decode_value("mcp.auth.revoke", payload)
    }
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> gateway::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}

fn decode_field<T: DeserializeOwned>(
    op: &str,
    mut value: Value,
    field: &str,
) -> gateway::Result<T> {
    let field_val = value
        .as_object_mut()
        .and_then(|obj| obj.remove(field))
        .ok_or_else(|| {
            GatewayError::Codec(format!("'{op}' response missing required field '{field}'"))
        })?;
    decode_value(op, field_val)
}
