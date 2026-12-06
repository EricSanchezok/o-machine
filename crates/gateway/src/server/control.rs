// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane JSON RPC endpoint (`POST /v1/control`) and unauthenticated health probe (`GET /healthz`).

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use proto::wire::ControlRequest;
use serde_json::json;

use super::ServerState;
use super::auth::{error_response, extract_http_bearer, map_kernel_error, read_bounded_body};
use crate::error::GatewayError;

pub(super) async fn handle_healthz(State(state): State<ServerState>) -> impl IntoResponse {
    let snap = state.kernel.metrics().snapshot();
    let machine_id = state.kernel.gateway().machine_id();
    Json(json!({
        "status": "ok",
        "machine_id": machine_id,
        "platform": proto::current_platform_target(),
        "active_data_sessions": snap.active_data_sessions,
        "active_extension_sessions": snap.active_extension_sessions,
        "active_bots": snap.active_bots,
        "foreground_busy": snap.foreground_busy,
    }))
}

pub(super) async fn handle_control(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let token = match extract_http_bearer(&headers) {
        Ok(token) => token,
        Err(err) => return error_response(&err),
    };
    let policy = match state.kernel.gateway().authenticate(&token) {
        Ok(policy) => policy,
        Err(err) => return error_response(&map_kernel_error(&err)),
    };
    // Tokens with `planes.extension` (e.g. remote `PlaneAccess::EXTENSION_ONLY` nodes) may invoke
    // non-sensitive read-only introspection ops (`skill.list`, `skill.get`, `status`, etc.);
    // `kernel::gateway::Gateway::handle_control` enforces per-op authorization strictly.
    if !policy.planes.control && !policy.planes.extension {
        return error_response(&GatewayError::Forbidden(format!(
            "token for '{}' lacks control-plane permission",
            policy.source_id
        )));
    }
    let body = match read_bounded_body(&headers, body, state.config.max_control_body_bytes).await {
        Ok(bytes) => bytes,
        Err(err) => return error_response(&err),
    };

    let req: ControlRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(err) => {
            return error_response(&GatewayError::InvalidArgument(format!(
                "invalid ControlRequest JSON: {err}"
            )));
        }
    };

    let req_cancel = state.shutdown.child();
    let _drop_guard = req_cancel.drop_guard();
    let resp = state
        .kernel
        .gateway()
        .handle_control(&token, req, &req_cancel)
        .await;
    Json(resp).into_response()
}
