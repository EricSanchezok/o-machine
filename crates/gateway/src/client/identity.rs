// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side cryptographic identity verification, profile management, and headless QR pairing
//! redemption (`OMachineClient::pair` / `pair_from_uri`, `fetch_identity`, `create_pairing_ticket`).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use kernel::identity::{generate_random_secret, verify_identity_snapshot};
pub use proto::identity::CreatePairingRequest;
use proto::identity::{
    IdentityProfilePatch, IdentitySnapshot, PairingRedeemRequest, PairingRedeemResponse,
    PairingTicket, PairingTicketSummary, SignedIdentityProfile,
};
use proto::{MachineId, PlaneAccess, SourceId};
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::endpoints::EndpointPool;
use super::{ClientConfig, OMachineClient, check_http_status, map_reqwest_err};
use crate::error::{GatewayError, Result};
use crate::protocol::{PATH_IDENTITY, PATH_PAIR_REDEEM};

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

impl PairOptions {
    /// Constructs [`PairOptions`] carrying only a human-readable device label.
    #[must_use]
    pub fn with_label(label: impl Into<String>) -> Self {
        Self {
            device_label: Some(label.into()),
            ..Self::default()
        }
    }

    /// Constructs [`PairOptions`] for a specific surface category (e.g. `"cli"`, `"ios"`, `"node"`)
    /// with an optional human-readable label.
    #[must_use]
    pub fn for_surface(kind: impl Into<String>, label: Option<String>) -> Self {
        Self {
            device_label: label,
            device_kind: Some(kind.into()),
            source_id: None,
        }
    }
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
    /// Three-plane authorization mask granted to this device's token.
    pub planes: PlaneAccess,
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
            .field("planes", &self.planes)
            .finish_non_exhaustive()
    }
}

impl OMachineClient {
    /// Parses a compact `om://p/<base64url>` QR URI, redeems it directly against the server, offline-verifies
    /// the KERI `IdentityLog` and live challenge proof against `ticket.machine_id`, and returns a
    /// ready-to-use [`PairedClient`].
    pub async fn pair_from_uri(uri: &str, options: PairOptions) -> Result<PairedClient> {
        let ticket = PairingTicket::from_uri(uri)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        Self::pair(&ticket, options).await
    }

    /// Redeems a [`PairingTicket`] directly against the server, racing candidate endpoints if needed,
    /// offline-verifying `MachineId` + Ed25519 challenge signature, and constructing a pinned [`OMachineClient`].
    pub async fn pair(ticket: &PairingTicket, options: PairOptions) -> Result<PairedClient> {
        let connect_timeout = Duration::from_secs(15);
        let request_timeout = Duration::from_secs(60);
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
            planes: redeemed.planes,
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
        // Verify the returned SignedIdentityProfile offline against the verified KERI identity log
        // before trusting or merging any updated endpoints.
        let snapshot = self.fetch_identity(false).await?;
        let verified_log = kernel::identity::verify_identity_log(&snapshot.log)
            .map_err(|err| GatewayError::IdentityVerification(err.to_string()))?;
        kernel::identity::verify_signed_profile(&verified_log, &signed)
            .map_err(|err| GatewayError::IdentityVerification(err.to_string()))?;
        self.endpoints.merge_endpoints(&signed.profile.endpoints);
        Ok(signed)
    }

    /// Creates a short-lived single-use pairing ticket via Control Plane `"pair.create"` so this
    /// authenticated peer device can display a QR code for a joining device.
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
