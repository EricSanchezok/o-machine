// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Public cryptographic identity endpoint (`GET /v1/identity`) and single-use pairing ticket
//! redemption endpoint (`POST /v1/pair/redeem`).

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use proto::pairing::PairingRedeemRequest;
use serde::Deserialize;

use super::auth::{error_response, map_kernel_error};
use super::{MaybePeerIp, RateLimitBucket, ServerState};
use crate::error::GatewayError;

/// Maximum request body size accepted by `POST /v1/pair/redeem` (`16 KiB`).
pub(super) const MAX_PAIR_REDEEM_BODY_BYTES: usize = 16 * 1024;

#[derive(Debug, Default, Deserialize)]
pub(super) struct IdentityQuery {
    #[serde(default)]
    nonce: Option<String>,
}

pub(super) async fn handle_identity(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    Query(query): Query<IdentityQuery>,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(err) = state.check_rate_limit(RateLimitBucket::Identity, client_ip) {
        return error_response(&err);
    }
    match state
        .kernel
        .gateway()
        .identity_snapshot(query.nonce.as_deref())
    {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => error_response(&map_kernel_error(&err)),
    }
}

pub(super) async fn handle_pair_redeem(
    State(state): State<ServerState>,
    MaybePeerIp(peer_ip): MaybePeerIp,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let client_ip = state.resolve_client_ip(peer_ip, &headers);
    if let Err(err) = state.check_rate_limit(RateLimitBucket::PairRedeem, client_ip) {
        return error_response(&err);
    }
    if body.len() > MAX_PAIR_REDEEM_BODY_BYTES {
        return error_response(&GatewayError::PayloadTooLarge {
            max_bytes: MAX_PAIR_REDEEM_BODY_BYTES,
        });
    }
    let req: PairingRedeemRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(err) => {
            return error_response(&GatewayError::InvalidArgument(format!(
                "invalid PairingRedeemRequest JSON: {err}"
            )));
        }
    };
    match state.kernel.gateway().redeem_pairing_ticket(&req).await {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => error_response(&map_kernel_error(&err)),
    }
}
