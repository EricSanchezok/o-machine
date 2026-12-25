// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Control Plane JSON RPC endpoint (`POST /v1/control`) and unauthenticated health/liveness/readiness
//! probes (`GET /healthz`, `GET /livez`, `GET /readyz`).

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use proto::wire::ControlRequest;
use serde_json::json;

use super::auth::{error_response, extract_http_bearer, map_kernel_error, read_bounded_body};
use super::{MaybePeerIp, ServerState};
use crate::error::GatewayError;

fn no_store_json(status: StatusCode, value: serde_json::Value) -> Response {
    let mut resp = (status, Json(value)).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub(super) async fn handle_livez() -> Response {
    no_store_json(StatusCode::OK, json!({ "status": "live" }))
}

pub(super) async fn handle_readyz(State(state): State<ServerState>) -> Response {
    let draining = state.shutdown.is_cancelled();
    let machine_id = state.kernel.gateway().machine_id();
    if !draining && machine_id.is_some() {
        no_store_json(
            StatusCode::OK,
            json!({
                "status": "ready",
                "machine_id": machine_id,
            }),
        )
    } else {
        no_store_json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "status": "not_ready",
                "draining": draining,
                "machine_id": machine_id,
            }),
        )
    }
}

pub(super) async fn handle_healthz(State(state): State<ServerState>) -> Response {
    let machine_id = state.kernel.gateway().machine_id();
    if state.shutdown.is_cancelled() {
        return no_store_json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "status": "draining",
                "machine_id": machine_id,
            }),
        );
    }
    no_store_json(
        StatusCode::OK,
        json!({
            "status": "ok",
            "machine_id": machine_id,
        }),
    )
}

pub(super) async fn handle_control(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(err) = state.check_auth_allowed(client_ip) {
        return error_response(&err);
    }
    let token = match extract_http_bearer(&headers) {
        Ok(token) => token,
        Err(err) => {
            state.record_auth_failure(client_ip);
            return error_response(&err);
        }
    };
    let policy = match state.kernel.gateway().authenticate(&token) {
        Ok(policy) => policy,
        Err(err) => {
            state.record_auth_failure(client_ip);
            return error_response(&map_kernel_error(&err));
        }
    };
    // Scoped extension tokens (`PlaneAccess::EXTENSION`) and operator tokens both carry
    // `planes.control = true`; `kernel::gateway::Gateway::handle_control` enforces per-op
    // `ExtensionPermissions` strictly.
    if !policy.planes.control {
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
        .handle_control_with_formats(
            &token,
            req,
            super::presentation_formats(&headers),
            &req_cancel,
        )
        .await;
    let mut http_resp = Json(resp).into_response();
    http_resp
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    http_resp
}
