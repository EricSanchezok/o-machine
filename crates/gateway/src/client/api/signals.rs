// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane Signal Bus sub-client (`signal.list`, `signal.emit`).

use proto::Value;
use proto::signal::{SignalEmitReceipt, SignalEmitRequest, SignalSummary};
use serde_json::json;

use super::{ControlCallMeta, OMachineClient, decode_field, decode_value};
use crate::error::{GatewayError, Result};

/// Typed Signal Bus Control Plane operations (`signal.list`, `signal.emit`).
#[derive(Clone, Copy)]
pub struct SignalsApi<'a>(pub(super) &'a OMachineClient);

impl SignalsApi<'_> {
    /// Lists all online declared custom signal descriptors (`"signal.list"`).
    pub async fn list(&self) -> Result<Vec<SignalSummary>> {
        self.list_filtered(None).await
    }

    /// Lists online custom signal descriptors optionally filtered by `contract` (`signal:<family>[@<major>[.<minor>]]`).
    pub async fn list_filtered(&self, contract: Option<&str>) -> Result<Vec<SignalSummary>> {
        let mut body = serde_json::Map::new();
        if let Some(c) = contract {
            body.insert("contract".to_owned(), json!(c));
        }
        let payload = self
            .0
            .control_ok("signal.list", Value::Object(body))
            .await?;
        decode_field("signal.list", payload, "signals")
    }

    /// Emits a custom [`proto::signal::Signal::Custom`] onto the unified Signal Bus (`"signal.emit"`).
    pub async fn emit(&self, req: &SignalEmitRequest) -> Result<SignalEmitReceipt> {
        self.emit_with_meta(req, ControlCallMeta::default()).await
    }

    /// Emits a custom [`proto::signal::Signal::Custom`] while propagating explicit causal metadata
    /// (`parent_call_id` / `parent_signal_id`) across `Signal -> Control -> Signal` chains.
    pub async fn emit_with_meta(
        &self,
        req: &SignalEmitRequest,
        meta: ControlCallMeta,
    ) -> Result<SignalEmitReceipt> {
        let body = serde_json::to_value(req)
            .map_err(|err| GatewayError::Codec(format!("encode signal.emit request: {err}")))?;
        let payload = self
            .0
            .control_ok_with_meta("signal.emit", body, meta)
            .await?;
        decode_value("signal.emit", payload)
    }

    /// Shorthand emitting a root custom signal with `name` and JSON `payload`.
    pub async fn emit_simple(
        &self,
        name: impl Into<String>,
        payload: Value,
    ) -> Result<SignalEmitReceipt> {
        self.emit(&SignalEmitRequest::new(name, payload)).await
    }
}
