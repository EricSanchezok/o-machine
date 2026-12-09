// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `token.*`, `identity.*`, and `pair.*` authentication & machine-identity Control Plane RPC handlers.

use std::time::Duration;

use proto::Value;
use proto::identity::{IdentityProfilePatch, IdentitySignRequest};
use proto::pairing::CreatePairingRequest;
use proto::permissions::{CreateTokenRequest, RotateTokenRequest};
use serde_json::json;

use super::required_str;
use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::{AuthenticatedToken, TokenPolicy, parse_sha256_hex, sha256_digest};
use crate::gateway::pairing::PairingPolicy;

pub(super) async fn dispatch(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    op: &str,
    payload: Value,
) -> Result<Value> {
    match op {
        "token.whoami" => {
            let whoami = gw.whoami(caller);
            serde_json::to_value(&whoami).map_err(|e| {
                KernelError::InvalidArgument(format!("serialize token.whoami failed: {e}"))
            })
        }
        "token.list" => Ok(json!({ "tokens": gw.list_token_summaries() })),
        "token.create" => handle_token_create(gw, caller, payload).await,
        "token.rotate" => handle_token_rotate(gw, caller, payload).await,
        "token.put" => handle_token_put(gw, caller, &payload).await,
        "token.revoke" => {
            let id = required_str(&payload, "id")?;
            let revoked = gw.revoke_token_for_caller(caller, id).await?;
            Ok(json!({ "id": id, "revoked": revoked }))
        }
        "identity.get" => {
            let snap = gw.identity_snapshot(None)?;
            Ok(serde_json::to_value(snap).unwrap_or_else(|_| json!({})))
        }
        "identity.sign" => {
            let req: IdentitySignRequest = serde_json::from_value(payload).map_err(|e| {
                KernelError::InvalidArgument(format!("invalid identity.sign payload: {e}"))
            })?;
            let sig = gw.sign_source_payload(&caller.policy.source_id, &req)?;
            Ok(serde_json::to_value(sig).unwrap_or_else(|_| json!({})))
        }
        "identity.update_profile" => {
            let patch: IdentityProfilePatch = serde_json::from_value(payload).map_err(|e| {
                KernelError::InvalidArgument(format!(
                    "invalid identity.update_profile payload: {e}"
                ))
            })?;
            let profile = gw.update_identity_profile(patch).await?;
            Ok(json!({ "profile": profile }))
        }
        "pair.create" => handle_pair_create(gw, caller, payload).await,
        "pair.list" => Ok(json!({ "tickets": gw.list_pairing_tickets() })),
        "pair.revoke" => {
            let ticket_id = required_str(&payload, "ticket_id")?;
            let revoked = gw
                .revoke_pairing_ticket_for_caller(caller, ticket_id)
                .await?;
            Ok(json!({ "ticket_id": ticket_id, "revoked": revoked }))
        }
        _ => Err(KernelError::InvalidArgument(format!(
            "unknown auth/identity/pair op '{op}'"
        ))),
    }
}

async fn handle_token_create(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: Value,
) -> Result<Value> {
    let req: CreateTokenRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid token.create payload: {e}")))?;
    let created = gw.create_token_for_caller(caller, req).await?;
    serde_json::to_value(&created)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize token.create failed: {e}")))
}

async fn handle_token_rotate(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: Value,
) -> Result<Value> {
    let req: RotateTokenRequest = if payload.is_null() {
        RotateTokenRequest::default()
    } else {
        serde_json::from_value(payload).map_err(|e| {
            KernelError::InvalidArgument(format!("invalid token.rotate payload: {e}"))
        })?
    };
    let rotated = gw.rotate_token_for_caller(caller, req).await?;
    serde_json::to_value(&rotated)
        .map_err(|e| KernelError::InvalidArgument(format!("serialize token.rotate failed: {e}")))
}

async fn handle_token_put(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: &Value,
) -> Result<Value> {
    let id = required_str(payload, "id")?;
    let policy_val = payload
        .get("policy")
        .cloned()
        .ok_or_else(|| KernelError::InvalidArgument("missing 'policy'".to_owned()))?;
    let policy: TokenPolicy = serde_json::from_value(policy_val)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid 'policy': {e}")))?;

    let digest = if let Some(raw_secret) = payload.get("token").and_then(Value::as_str) {
        if raw_secret.is_empty() {
            return Err(KernelError::InvalidArgument(
                "'token' must not be empty".to_owned(),
            ));
        }
        sha256_digest(raw_secret.as_bytes())
    } else if let Some(hex_digest) = payload.get("sha256_hex").and_then(Value::as_str) {
        parse_sha256_hex(hex_digest)?
    } else {
        return Err(KernelError::InvalidArgument(
            "token.put requires either 'token' or 'sha256_hex'".to_owned(),
        ));
    };

    gw.put_token_digest_for_caller(caller, id, digest, policy.clone())
        .await?;
    Ok(json!({ "id": id, "policy": policy, "persisted": true }))
}

async fn handle_pair_create(
    gw: &Gateway,
    caller: &AuthenticatedToken,
    payload: Value,
) -> Result<Value> {
    let req: CreatePairingRequest = serde_json::from_value(payload)
        .map_err(|e| KernelError::InvalidArgument(format!("invalid pair.create payload: {e}")))?;
    if !caller.policy.planes.contains(req.planes) {
        return Err(KernelError::Unauthorized(format!(
            "caller planes '{}' cannot mint pairing ticket with broader planes '{}'",
            caller.policy.planes, req.planes
        )));
    }
    if caller.expires_at.is_some() {
        return Err(KernelError::Unauthorized(
            "expiring bearer token cannot mint non-expiring pairing tickets".to_owned(),
        ));
    }
    let policy = PairingPolicy {
        source_id: req.source_id,
        planes: req.planes,
        extension: req.extension,
    };
    let ttl = req.ttl_secs.map(Duration::from_secs);
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (summary, ticket) = gw
        .create_pairing_ticket(policy, ttl, label, req.endpoints)
        .await?;
    let uri = ticket
        .to_uri()
        .map_err(|e| KernelError::InvalidArgument(format!("encode pairing URI failed: {e}")))?;
    Ok(json!({
        "summary": summary,
        "ticket": ticket,
        "uri": uri,
    }))
}
