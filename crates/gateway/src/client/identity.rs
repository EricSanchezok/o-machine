// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side cryptographic identity verification, profile management, and headless QR pairing
//! redemption (`OMachineClient::pair` / `pair_from_uri`, `fetch_identity`, `create_pairing_ticket`).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use kernel::identity::{generate_random_secret, verify_identity_snapshot};
use proto::identity::{
    IdentityProfilePatch, IdentitySnapshot, PairingRedeemRequest, PairingRedeemResponse,
    PairingTicket, PairingTicketSummary, SignedIdentityProfile,
};
use proto::{MachineId, SourceId};
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::endpoints::EndpointPool;
use super::{ClientConfig, OMachineClient, check_http_status, map_reqwest_err};
use crate::error::{GatewayError, Result};
use crate::protocol::{PATH_IDENTITY, PATH_PAIR_REDEEM};

/// Parameters sent by an authenticated peer device to mint a single-use pairing ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePairingRequest {
    /// Optional pinned `SourceId` (`None` = open peer ticket where the joining device identifies itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Grants Data Plane WebSocket access (`WS /v1/data`).
    pub allow_data: bool,
    /// Grants Control Plane RPC and raw blob access (`POST /v1/control`, `/v1/blobs`).
    pub allow_control: bool,
    /// Grants Capability Plane reverse remote-node access (`WS /v1/capability`).
    pub allow_capability: bool,
    /// Optional time-to-live in seconds (`10..=86400`; defaults to `300`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Optional human-readable label (e.g. `"Eric's iPhone 16"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional explicit endpoint list overriding the server profile's advertised endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<String>>,
}

impl CreatePairingRequest {
    /// Creates an open, full three-plane peer pairing request (recommended default for personal devices).
    #[must_use]
    pub const fn full_peer() -> Self {
        Self::full(None)
    }

    /// Creates a Data-Plane-only pairing request (ideal for restricted chat bridges).
    #[must_use]
    pub const fn data_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: false,
            allow_capability: false,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }

    /// Creates a Capability-Plane-only pairing request (ideal for remote device nodes and MCUs).
    #[must_use]
    pub const fn capability_only(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: false,
            allow_control: false,
            allow_capability: true,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }

    /// Creates a full three-plane pairing request with an optional pinned `SourceId`.
    #[must_use]
    pub const fn full(source_id: Option<SourceId>) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: true,
            allow_capability: true,
            ttl_secs: None,
            label: None,
            endpoints: None,
        }
    }
}

/// Optional self-identification hints sent by a joining device during pairing ticket redemption.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PairOptions {
    /// Human-readable device label persisted in the server's `TokenStore` (e.g. `"Eric's MacBook"`).
    pub device_label: Option<String>,
    /// Surface category prefix (`"cli"`, `"desktop"`, `"ios"`, `"node"`) used when deriving a
    /// `SourceId` for an open peer ticket.
    pub device_kind: Option<String>,
    /// Explicit `SourceId` requested by the joining device (honored strictly on open tickets).
    pub source_id: Option<SourceId>,
}

/// Ticket bundle returned to an authenticated device for local QR code rendering or sharing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPairingTicket {
    /// Non-secret ticket metadata (`ticket_id`, optional `source_id`, granted planes, expiration).
    pub summary: PairingTicketSummary,
    /// Structured single-use pairing ticket.
    pub ticket: PairingTicket,
    /// Compact `om://p/<base64url>` URI ready to encode into a QR code.
    pub uri: String,
}

/// Verified outcome returned to the joining device after redeeming a single-use pairing ticket.
pub struct PairedClient {
    /// Ready-to-use [`OMachineClient`] pinned to `machine_id` with merged endpoints.
    pub client: OMachineClient,
    /// Verified immutable [`MachineId`] of the paired O-Machine server.
    pub machine_id: MachineId,
    /// Newly minted independent bearer token to persist in the device's OS Keychain/config.
    pub token: String,
    /// Server-assigned token identifier (used for future single-device revocation).
    pub token_id: String,
    /// Authoritative `SourceId` bound to this device's token.
    pub source_id: SourceId,
    /// Human-readable device label persisted in the server's `TokenStore`.
    pub label: Option<String>,
    /// Whether Data Plane access was granted.
    pub allow_data: bool,
    /// Whether Control Plane access was granted.
    pub allow_control: bool,
    /// Whether Capability Plane access was granted.
    pub allow_capability: bool,
    /// Cryptographically verified identity snapshot (log + profile + live challenge proof).
    pub identity: IdentitySnapshot,
}

impl fmt::Debug for PairedClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedClient")
            .field("machine_id", &self.machine_id)
            .field("token", &"[REDACTED]")
            .field("token_id", &self.token_id)
            .field("source_id", &self.source_id)
            .field("label", &self.label)
            .field("allow_data", &self.allow_data)
            .field("allow_control", &self.allow_control)
            .field("allow_capability", &self.allow_capability)
            .finish_non_exhaustive()
    }
}

impl OMachineClient {
    /// Parses a compact `om://p/<base64url>` QR URI, redeems it directly against the server, offline-verifies
    /// the KERI `IdentityLog` and live challenge proof against `ticket.machine_id`, and returns a
    /// ready-to-use [`PairedClient`].
    pub async fn pair_from_uri(uri: &str, device_label: Option<String>) -> Result<PairedClient> {
        Self::pair_from_uri_with(
            uri,
            PairOptions {
                device_label,
                ..PairOptions::default()
            },
        )
        .await
    }

    /// Parses a compact `om://p/<base64url>` QR URI and redeems it with explicit [`PairOptions`].
    pub async fn pair_from_uri_with(uri: &str, options: PairOptions) -> Result<PairedClient> {
        let ticket = PairingTicket::from_uri(uri)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        Self::pair_with(&ticket, options).await
    }

    /// Redeems a [`PairingTicket`] directly against the server, racing candidate endpoints if needed,
    /// offline-verifying `MachineId` + Ed25519 challenge signature, and constructing a pinned [`OMachineClient`].
    pub async fn pair(
        ticket: &PairingTicket,
        device_label: Option<String>,
    ) -> Result<PairedClient> {
        Self::pair_with(
            ticket,
            PairOptions {
                device_label,
                ..PairOptions::default()
            },
        )
        .await
    }

    /// Redeems a [`PairingTicket`] directly against the server with explicit [`PairOptions`].
    pub async fn pair_with(ticket: &PairingTicket, options: PairOptions) -> Result<PairedClient> {
        let connect_timeout = Duration::from_secs(15);
        let request_timeout = Duration::from_secs(30);
        let pool = Arc::new(EndpointPool::new(
            &ticket.endpoints,
            connect_timeout,
            request_timeout,
        )?);

        let target_endpoint = if pool.len() > 1 {
            pool.probe_and_select(Some(&ticket.machine_id), connect_timeout)
                .await?
        } else {
            pool.active_endpoint()
        };

        let client_nonce = generate_random_secret("om_nonce_", 24);
        let req_body = serde_json::to_vec(&PairingRedeemRequest {
            code: ticket.code.clone(),
            client_nonce: client_nonce.clone(),
            device_label: options.device_label,
            device_kind: options.device_kind,
            source_id: options.source_id,
        })
        .map_err(|err| {
            GatewayError::Codec(format!("serialize PairingRedeemRequest failed: {err}"))
        })?;

        let url = format!("{target_endpoint}{PATH_PAIR_REDEEM}");
        let resp = pool
            .http_for(&target_endpoint)
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(req_body)
            .send()
            .await
            .map_err(|e| map_reqwest_err(&e))?;
        let resp = check_http_status(resp).await?;
        let bytes = resp.bytes().await.map_err(|e| map_reqwest_err(&e))?;
        let redeemed: PairingRedeemResponse = serde_json::from_slice(&bytes).map_err(|err| {
            GatewayError::Codec(format!("decode PairingRedeemResponse failed: {err}"))
        })?;

        verify_snapshot_or_mismatch(
            &redeemed.identity,
            Some(&ticket.machine_id),
            Some(&client_nonce),
        )?;

        pool.merge_endpoints(&redeemed.identity.profile.profile.endpoints);
        let merged_endpoints = pool.endpoints_snapshot();
        let mut cfg = ClientConfig::with_endpoints(merged_endpoints, redeemed.token.clone());
        cfg.expected_machine_id = Some(redeemed.identity.machine_id.clone());

        let client = Self {
            endpoints: pool,
            config: Arc::new(cfg),
        };
        Ok(PairedClient {
            client,
            machine_id: redeemed.identity.machine_id.clone(),
            token: redeemed.token,
            token_id: redeemed.token_id,
            source_id: redeemed.source_id,
            label: redeemed.label,
            allow_data: redeemed.allow_data,
            allow_control: redeemed.allow_control,
            allow_capability: redeemed.allow_capability,
            identity: redeemed.identity,
        })
    }

    /// Fetches and cryptographically verifies the server's public identity (`GET /v1/identity`),
    /// optionally issuing a fresh random nonce challenge and merging newly advertised endpoints.
    pub async fn fetch_identity(&self, verify_challenge: bool) -> Result<IdentitySnapshot> {
        let nonce = verify_challenge.then(|| generate_random_secret("om_nonce_", 24));
        let path = nonce.as_deref().map_or_else(
            || PATH_IDENTITY.to_owned(),
            |n| format!("{PATH_IDENTITY}?nonce={n}"),
        );
        let bytes = self.get_public_bytes(&path).await?;
        let snapshot: IdentitySnapshot = serde_json::from_slice(&bytes).map_err(|err| {
            GatewayError::Codec(format!("decode /v1/identity response failed: {err}"))
        })?;
        verify_snapshot_or_mismatch(
            &snapshot,
            self.config.expected_machine_id.as_ref(),
            nonce.as_deref(),
        )?;
        self.endpoints
            .merge_endpoints(&snapshot.profile.profile.endpoints);
        Ok(snapshot)
    }

    /// Updates mutable server identity profile fields (`display_name`, `handle`, `endpoints`) via
    /// Control Plane `"identity.update_profile"` and verifies the newly signed profile offline.
    pub async fn update_identity_profile(
        &self,
        patch: &IdentityProfilePatch,
    ) -> Result<SignedIdentityProfile> {
        let payload = serde_json::to_value(patch).map_err(|err| {
            GatewayError::Codec(format!("serialize IdentityProfilePatch failed: {err}"))
        })?;
        let payload = self.control_ok("identity.update_profile", payload).await?;
        let profile_val = payload.get("profile").cloned().ok_or_else(|| {
            GatewayError::Codec("identity.update_profile response missing 'profile'".to_owned())
        })?;
        let signed: SignedIdentityProfile = serde_json::from_value(profile_val).map_err(|err| {
            GatewayError::Codec(format!("decode SignedIdentityProfile failed: {err}"))
        })?;
        self.endpoints.merge_endpoints(&signed.profile.endpoints);
        Ok(signed)
    }

    /// Creates a short-lived single-use pairing ticket via Control Plane `"pair.create"` so this
    /// authenticated admin device (Device A) can display a QR code for a joining device (Device B).
    pub async fn create_pairing_ticket(
        &self,
        req: &CreatePairingRequest,
    ) -> Result<CreatedPairingTicket> {
        let payload = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize CreatePairingRequest failed: {err}"))
        })?;
        let resp = self.control_ok("pair.create", payload).await?;
        serde_json::from_value(resp).map_err(|err| {
            GatewayError::Codec(format!("decode CreatedPairingTicket failed: {err}"))
        })
    }

    /// Lists currently active unredeemed pairing tickets via Control Plane `"pair.list"`.
    pub async fn list_pairing_tickets(&self) -> Result<Vec<PairingTicketSummary>> {
        let resp = self.control_ok("pair.list", json!({})).await?;
        let val = resp.get("tickets").cloned().unwrap_or_else(|| json!([]));
        serde_json::from_value(val)
            .map_err(|err| GatewayError::Codec(format!("decode pair.list tickets failed: {err}")))
    }

    /// Revokes an unredeemed pairing ticket by `ticket_id` via Control Plane `"pair.revoke"`.
    pub async fn revoke_pairing_ticket(&self, ticket_id: &str) -> Result<bool> {
        let resp = self
            .control_ok("pair.revoke", json!({ "ticket_id": ticket_id }))
            .await?;
        Ok(resp
            .get("revoked")
            .and_then(proto::Value::as_bool)
            .unwrap_or(false))
    }
}

fn verify_snapshot_or_mismatch(
    snapshot: &IdentitySnapshot,
    expected_machine_id: Option<&MachineId>,
    expected_nonce: Option<&str>,
) -> Result<()> {
    if let Some(expected) = expected_machine_id
        && &snapshot.machine_id != expected
    {
        return Err(GatewayError::IdentityMismatch {
            expected: expected.to_string(),
            actual: snapshot.machine_id.to_string(),
        });
    }
    verify_identity_snapshot(snapshot, expected_machine_id, expected_nonce)
        .map(|_| ())
        .map_err(|err| GatewayError::IdentityVerification(err.to_string()))
}
