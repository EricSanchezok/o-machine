// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `token.{whoami,list,create,rotate,revoke}` bearer token management domain sub-client.

use proto::control::TokenWhoami;
use proto::permissions::{
    CreateTokenRequest, CreatedToken, RotateTokenRequest, RotatedToken, TokenSummary,
};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for bearer token management RPCs (`token.*`).
#[derive(Debug, Clone, Copy)]
pub struct TokensApi<'a>(pub(super) &'a OMachineClient);

impl TokensApi<'_> {
    /// Inspects the calling bearer token's redacted identity, planes, permissions, and `machine_id`
    /// (`"token.whoami"`).
    pub async fn whoami(&self) -> Result<TokenWhoami> {
        let payload = self.0.control_ok("token.whoami", json!({})).await?;
        decode_value("token.whoami", payload)
    }

    /// Lists non-secret summaries of all active bearer tokens (`"token.list"`).
    pub async fn list(&self) -> Result<Vec<TokenSummary>> {
        let payload = self.0.control_ok("token.list", json!({})).await?;
        decode_field("token.list", payload, "tokens")
    }

    /// Mints and persists a brand-new scoped 256-bit bearer token directly (`"token.create"`).
    pub async fn create(&self, req: &CreateTokenRequest) -> Result<CreatedToken> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize CreateTokenRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("token.create", body).await?;
        decode_value("token.create", payload)
    }

    /// Atomically rotates a persisted bearer token (or the caller's own token when `req.id` is `None`)
    /// via Control Plane `"token.rotate"`.
    pub async fn rotate(&self, req: &RotateTokenRequest) -> Result<RotatedToken> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize RotateTokenRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("token.rotate", body).await?;
        decode_value("token.rotate", payload)
    }

    /// Revokes a persisted bearer token by ID (`"token.revoke"`), returning `true` when revoked.
    pub async fn revoke(&self, id: &str) -> Result<bool> {
        let payload = self
            .0
            .control_ok("token.revoke", json!({ "id": id }))
            .await?;
        decode_field("token.revoke", payload, "revoked")
    }
}
