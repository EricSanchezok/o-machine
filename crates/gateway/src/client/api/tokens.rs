// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `token.{list,revoke}` bearer token management domain sub-client.

use proto::permissions::TokenSummary;
use serde_json::json;

use super::decode_field;
use crate::client::OMachineClient;
use crate::error::Result;

/// Zero-cost borrowed sub-client for bearer token management RPCs (`token.*`).
#[derive(Debug, Clone, Copy)]
pub struct TokensApi<'a>(pub(super) &'a OMachineClient);

impl TokensApi<'_> {
    /// Lists non-secret summaries of all active bearer tokens (`"token.list"`).
    pub async fn list(&self) -> Result<Vec<TokenSummary>> {
        let payload = self.0.control_ok("token.list", json!({})).await?;
        decode_field("token.list", payload, "tokens")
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
