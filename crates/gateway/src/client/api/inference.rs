// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `inference.generate` single-shot metered LLM generation domain sub-client.

use proto::oracle::{InferenceGenerateRequest, InferenceGenerateResult};

use super::decode_value;
use crate::client::OMachineClient;
use crate::error::{GatewayError, Result};

/// Zero-cost borrowed sub-client for `inference.*` RPCs.
#[derive(Debug, Clone, Copy)]
pub struct InferenceApi<'a>(pub(super) &'a OMachineClient);

impl InferenceApi<'_> {
    /// Executes a metered single-shot non-tool LLM generation via kernel `Oracle` (`"inference.generate"`).
    pub async fn generate(
        &self,
        req: &InferenceGenerateRequest,
    ) -> Result<InferenceGenerateResult> {
        let body = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize InferenceGenerateRequest failed: {err}"))
        })?;
        let payload = self.0.control_ok("inference.generate", body).await?;
        decode_value("inference.generate", payload)
    }
}
