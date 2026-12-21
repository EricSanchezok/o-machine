// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pre-upgrade HTTP/WebSocket authentication extraction and structured HTTP error mapping.

use axum::Json;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, RETRY_AFTER,
    SEC_WEBSOCKET_PROTOCOL, WWW_AUTHENTICATE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use kernel::KernelError;
use serde_json::json;

use crate::codec::CodecKind;
use crate::error::{GatewayError, Result};
use crate::protocol::{parse_bearer_authorization, parse_ws_subprotocols};

/// Authenticated WebSocket upgrade context resolved BEFORE switching protocols.
pub(super) struct WsUpgradeAuth {
    pub(super) token: String,
    pub(super) codec: CodecKind,
    pub(super) echo_subprotocol: Option<&'static str>,
}

/// Extracts a bearer token from standard HTTP `Authorization: Bearer <token>`.
pub(super) fn extract_http_bearer(headers: &HeaderMap) -> Result<String> {
    let raw = headers
        .get(AUTHORIZATION)
        .and_then(|val| val.to_str().ok())
        .ok_or_else(|| {
            GatewayError::Unauthorized("missing Authorization: Bearer <token> header".to_owned())
        })?;
    parse_bearer_authorization(raw)
        .ok_or_else(|| GatewayError::Unauthorized("malformed Authorization header".to_owned()))
}

/// Reads an HTTP request body up to `max_bytes` strictly *after* authentication has succeeded,
/// rejecting oversized `Content-Length` headers before allocating any buffer.
pub(super) async fn read_bounded_body(
    headers: &HeaderMap,
    body: Body,
    max_bytes: usize,
) -> Result<Bytes> {
    if let Some(cl) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        && cl > max_bytes
    {
        return Err(GatewayError::PayloadTooLarge { max_bytes });
    }
    to_bytes(body, max_bytes)
        .await
        .map_err(|_| GatewayError::PayloadTooLarge { max_bytes })
}

/// Extracts bearer token and negotiated codec subprotocol for WebSocket upgrades.
///
/// Prefers `Authorization: Bearer <token>`, falling back to browser-compatible
/// `Sec-WebSocket-Protocol: o-machine.v1, bearer.<token>` while NEVER echoing `bearer.*`.
pub(super) fn extract_ws_upgrade_auth(headers: &HeaderMap) -> Result<WsUpgradeAuth> {
    let subproto_headers: Vec<&str> = headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|val| val.to_str().ok())
        .collect();
    let offer = parse_ws_subprotocols(subproto_headers)?;

    let header_token = headers
        .get(AUTHORIZATION)
        .and_then(|val| val.to_str().ok())
        .and_then(parse_bearer_authorization);

    let token = header_token.or(offer.bearer_token).ok_or_else(|| {
        GatewayError::Unauthorized(
            "missing bearer token in Authorization header or Sec-WebSocket-Protocol".to_owned(),
        )
    })?;

    Ok(WsUpgradeAuth {
        token,
        codec: offer.codec,
        echo_subprotocol: offer.echo_subprotocol,
    })
}

/// Maps a [`KernelError`] into an appropriate [`GatewayError`] for HTTP/handshake boundaries.
pub(super) fn map_kernel_error(err: &KernelError) -> GatewayError {
    match err {
        KernelError::Unauthorized(msg) => GatewayError::Unauthorized(msg.clone()),
        KernelError::InvalidArgument(msg) => GatewayError::InvalidArgument(msg.clone()),
        KernelError::InvalidId(id_err) => GatewayError::InvalidArgument(id_err.to_string()),
        KernelError::BlobNotFound(id) => GatewayError::NotFound(format!("blob '{id}' not found")),
        KernelError::BotNotFound(id) => GatewayError::NotFound(format!("bot '{id}' not found")),
        other => GatewayError::Http {
            status: 500,
            message: other.to_string(),
        },
    }
}

/// Renders a [`GatewayError`] into a consistent JSON HTTP error response with RFC 9110/6750 headers.
pub(super) fn error_response(err: &GatewayError) -> Response {
    let status = match err {
        GatewayError::Unauthorized(_)
        | GatewayError::IdentityMismatch { .. }
        | GatewayError::IdentityVerification(_) => {
            tracing::warn!(code = err.code(), error = %err, "gateway request unauthorized");
            StatusCode::UNAUTHORIZED
        }
        GatewayError::Forbidden(_) => {
            tracing::warn!(code = err.code(), error = %err, "gateway request forbidden");
            StatusCode::FORBIDDEN
        }
        GatewayError::InvalidArgument(_)
        | GatewayError::Codec(_)
        | GatewayError::InsecureEndpoint(_) => StatusCode::BAD_REQUEST,
        GatewayError::NotFound(_) => StatusCode::NOT_FOUND,
        GatewayError::PayloadTooLarge { .. } | GatewayError::FrameTooLarge { .. } => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        GatewayError::RateLimited {
            retry_after_secs, ..
        } => {
            tracing::warn!(
                code = err.code(),
                retry_after_secs = ?retry_after_secs,
                "gateway request rate limited"
            );
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "code": err.code(),
                    "error": err.to_string(),
                    "retryable": true,
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Some(secs) = retry_after_secs
                && let Ok(val) = HeaderValue::from_str(&secs.to_string())
            {
                resp.headers_mut().insert(RETRY_AFTER, val);
            }
            return resp;
        }
        GatewayError::RangeNotSatisfiable { total_bytes } => {
            let mut resp = (
                StatusCode::RANGE_NOT_SATISFIABLE,
                Json(json!({
                    "code": err.code(),
                    "error": err.to_string(),
                    "retryable": false,
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_bytes}")) {
                resp.headers_mut().insert(CONTENT_RANGE, val);
            }
            return resp;
        }
        GatewayError::Timeout(_) => StatusCode::REQUEST_TIMEOUT,
        GatewayError::Control { retryable, .. } => {
            if *retryable {
                StatusCode::BAD_GATEWAY
            } else {
                StatusCode::BAD_REQUEST
            }
        }
        GatewayError::Http { status, .. } => {
            StatusCode::from_u16(*status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        }
        GatewayError::Connect(_)
        | GatewayError::OutcomeUnknown(_)
        | GatewayError::WebSocket(_)
        | GatewayError::Closed(_)
        | GatewayError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };

    let mut resp = (
        status,
        Json(json!({
            "code": err.code(),
            "error": err.to_string(),
            "retryable": err.is_retryable(),
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    resp
}
