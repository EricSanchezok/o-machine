// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Narrow Contact ingress and scoped local-client HTTP operations.

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use kernel::KernelError;
use kernel::gateway::ControlContext;
use proto::actor::Actor;
use proto::{
    ContactClientRequest, ContactGatewayIngress, ContactInvitationRedemption, ExtensionId, Value,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::auth::{error_response, extract_http_bearer, map_kernel_error, read_bounded_body};
use super::{MaybePeerIp, RateLimitBucket, ServerState};
use crate::error::{GatewayError, Result};
use crate::protocol::{PATH_CONTACT_CLIENT, PATH_CONTACT_INBOX, PATH_CONTACT_INVITATION_REDEEM};

const MAX_CONTACT_CLIENT_BODY_BYTES: usize = proto::CONTACT_MAX_ENVELOPE_BYTES + 32 * 1024;
const CONTACT_NAMESPACE: &str = "contact";
const CONTROL_CLIENT_DISPATCH: &str = "client.dispatch";
const CONTROL_GATEWAY_RECEIVE: &str = "gateway.receive";
const CONTROL_GATEWAY_REDEEM_INVITATION: &str = "gateway.redeem_invitation";

#[derive(Serialize)]
struct ContactClientDispatchPayload<'a> {
    credential: &'a str,
    request: &'a ContactClientRequest,
}

pub(super) async fn handle_inbox(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(error) = state.check_rate_limit(RateLimitBucket::Identity, client_ip) {
        return error_response(&error);
    }
    let bytes = match read_bounded_body(
        &headers,
        body,
        proto::CONTACT_MAX_ENVELOPE_BYTES.saturating_add(512),
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(error) => return error_response(&error),
    };
    if let Err(error) = validate_content_type(&headers, PATH_CONTACT_INBOX) {
        return error_response(&error);
    }
    let request: ContactGatewayIngress = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => {
            return error_response(&GatewayError::InvalidArgument(format!(
                "invalid contact ingress request: {error}"
            )));
        }
    };
    match invoke_contact_service::<_, proto::ContactGatewayReceipt>(
        &state,
        CONTROL_GATEWAY_RECEIVE,
        &request,
    )
    .await
    {
        Ok(receipt) => json_response(StatusCode::ACCEPTED, &receipt),
        Err(error) => error_response(&error),
    }
}

pub(super) async fn handle_client(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(error) = state.check_rate_limit(RateLimitBucket::Identity, client_ip) {
        return error_response(&error);
    }
    let credential = match extract_http_bearer(&headers) {
        Ok(credential) => credential,
        Err(error) => return error_response(&error),
    };
    let bytes = match read_bounded_body(&headers, body, MAX_CONTACT_CLIENT_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(&error),
    };
    if let Err(error) = validate_content_type(&headers, PATH_CONTACT_CLIENT) {
        return error_response(&error);
    }
    let request: ContactClientRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => {
            return error_response(&GatewayError::InvalidArgument(format!(
                "invalid contact client request: {error}"
            )));
        }
    };
    let payload = match serde_json::to_value(ContactClientDispatchPayload {
        credential: &credential,
        request: &request,
    }) {
        Ok(payload) => payload,
        Err(error) => {
            return error_response(&GatewayError::Codec(format!(
                "encode scoped contact request: {error}"
            )));
        }
    };
    match invoke_contact_value(&state, CONTROL_CLIENT_DISPATCH, payload).await {
        Ok(value) => json_response(StatusCode::OK, &value),
        Err(error) => error_response(&error),
    }
}

pub(super) async fn handle_invitation_redeem(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(error) = state.check_rate_limit(RateLimitBucket::Identity, client_ip) {
        return error_response(&error);
    }
    if let Err(error) = validate_content_type(&headers, PATH_CONTACT_INVITATION_REDEEM) {
        return error_response(&error);
    }
    let bytes = match read_bounded_body(&headers, body, 512 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(&error),
    };
    let request: ContactInvitationRedemption = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => {
            return error_response(&GatewayError::InvalidArgument(format!(
                "invalid contact invitation redemption: {error}"
            )));
        }
    };
    match invoke_contact_service::<_, proto::ContactInvitationRedemptionReceipt>(
        &state,
        CONTROL_GATEWAY_REDEEM_INVITATION,
        &request,
    )
    .await
    {
        Ok(receipt) => json_response(StatusCode::OK, &receipt),
        Err(error) => error_response(&error),
    }
}

async fn invoke_contact_service<T: Serialize, R: DeserializeOwned>(
    state: &ServerState,
    action: &str,
    request: &T,
) -> Result<R> {
    let payload = serde_json::to_value(request)
        .map_err(|error| GatewayError::Codec(format!("encode contact ingress payload: {error}")))?;
    let value = invoke_contact_value(state, action, payload).await?;
    serde_json::from_value(value)
        .map_err(|error| GatewayError::Codec(format!("decode contact extension response: {error}")))
}

async fn invoke_contact_value(state: &ServerState, action: &str, payload: Value) -> Result<Value> {
    let extension_id = ExtensionId::new("contact").map_err(|error| {
        GatewayError::InvalidArgument(format!("invalid contact extension ID: {error}"))
    })?;
    let actor = Actor::Extension { id: extension_id };
    let cancel = state.shutdown.child();
    let _drop_guard = cancel.drop_guard();
    state
        .kernel
        .gateway()
        .invoke_control_service(
            CONTACT_NAMESPACE,
            action,
            payload,
            ControlContext::new(actor, cancel),
        )
        .await
        .map_err(|error| match error {
            KernelError::Unauthorized(message)
                if matches!(
                    action,
                    CONTROL_GATEWAY_RECEIVE | CONTROL_GATEWAY_REDEEM_INVITATION
                ) =>
            {
                GatewayError::Forbidden(message)
            }
            KernelError::Unauthorized(message) => GatewayError::Unauthorized(message),
            KernelError::InvalidArgument(message) => GatewayError::InvalidArgument(message),
            KernelError::BotNotFound(_) | KernelError::BlobNotFound(_) => {
                GatewayError::NotFound("contact resource not found".to_owned())
            }
            other => map_kernel_error(&other),
        })
}

fn validate_content_type(headers: &HeaderMap, path: &str) -> Result<()> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    {
        Ok(())
    } else {
        Err(GatewayError::InvalidArgument(format!(
            "{path} requires Content-Type: application/json"
        )))
    }
}

fn json_response<T: Serialize>(status: StatusCode, value: &T) -> Response {
    if let Ok(value) = serde_json::to_value(value) {
        let mut response = (status, axum::Json(value)).into_response();
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    } else {
        let mut response = (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({
                "error": "contact response encoding failed"
            })),
        )
            .into_response();
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}
