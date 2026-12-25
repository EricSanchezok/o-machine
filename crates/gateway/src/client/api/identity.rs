// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Client-side cryptographic identity verification (`IdentityApi`), headless QR pairing redemption
//! (`OMachineClient::pair` / `pair_from_uri`), and pairing ticket management (`PairingApi`),
//! built directly on stateless `proto::identity::verify` with zero `kernel` dependency.

use std::fmt;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::HeaderValue;
use http::header::CONTENT_TYPE;
use proto::identity::verify::{
    verify_identity_log, verify_identity_snapshot, verify_signed_profile,
};
use proto::identity::{
    IdentityProfilePatch, IdentitySignRequest, IdentitySignature, IdentitySnapshot,
    SignedIdentityProfile,
};
use proto::pairing::{
    CreatePairingRequest, PairingRedeemRequest, PairingRedeemResponse, PairingTicket,
    PairingTicketSummary,
};
use proto::{IrohRelayMode, MachineId, PlaneAccess, SourceId};
use rand::Rng as _;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{decode_field, decode_value};
use crate::client::endpoints::{EndpointPool, ensure_endpoint_transport_allowed};
use crate::client::transport::{ClientTransport, HttpRequestBody, HttpRequestSpec};
use crate::client::{ClientConfig, OMachineClient, check_http_response};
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
    /// Explicitly permits redeeming a pairing ticket over non-loopback plaintext `http://` endpoints
    /// (`false` by default; `localhost`/`127.0.0.0/8`/`[::1]` is always allowed).
    pub allow_insecure_http: bool,
    /// Relay configuration used when dialing `iroh://` endpoints in the pairing ticket.
    pub iroh_relay_mode: IrohRelayMode,
    /// Custom relay URLs used when `iroh_relay_mode == IrohRelayMode::Custom`.
    pub iroh_relay_urls: Vec<String>,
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
            ..Self::default()
        }
    }
}

/// Ticket bundle returned to an authenticated device for local QR code rendering or sharing.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPairingTicket {
    /// Non-secret ticket metadata (`ticket_id`, optional `source_id`, granted planes, expiration).
    pub summary: PairingTicketSummary,
    /// Structured single-use pairing ticket.
    pub ticket: PairingTicket,
    /// Compact `om://p/<base64url>` URI ready to encode into a QR code.
    pub uri: String,
}

impl fmt::Debug for CreatedPairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedPairingTicket")
            .field("summary", &self.summary)
            .field("ticket", &self.ticket)
            .field("uri", &"[redacted]")
            .finish()
    }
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
    /// Optional least-privilege extension permission scope bound to the paired token.
    pub extension: Option<proto::ExtensionPermissions>,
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
            .field("extension", &self.extension)
            .finish_non_exhaustive()
    }
}

/// Zero-cost borrowed sub-client for cryptographic machine identity RPCs (`/v1/identity`, `identity.*`).
#[derive(Debug, Clone, Copy)]
pub struct IdentityApi<'a>(pub(super) &'a OMachineClient);

impl IdentityApi<'_> {
    /// Fetches and cryptographically verifies the server's public identity (`GET /v1/identity`),
    /// optionally issuing a fresh random nonce challenge and merging newly advertised endpoints.
    pub async fn fetch(&self, verify_challenge: bool) -> Result<IdentitySnapshot> {
        let nonce = verify_challenge.then(generate_random_nonce);
        let path = nonce.as_deref().map_or_else(
            || PATH_IDENTITY.to_owned(),
            |n| format!("{PATH_IDENTITY}?nonce={n}"),
        );
        let bytes = self.0.get_public_bytes(&path).await?;
        let snapshot: IdentitySnapshot = serde_json::from_slice(&bytes).map_err(|err| {
            GatewayError::Codec(format!("decode /v1/identity response failed: {err}"))
        })?;
        verify_snapshot_or_mismatch(
            &snapshot,
            self.0.config.expected_machine_id.as_ref(),
            nonce.as_deref(),
        )?;
        self.0.record_verified_profile(&snapshot.profile);
        Ok(snapshot)
    }

    /// Updates mutable server identity profile fields (`display_name`, `handle`, `endpoints`) via
    /// Control Plane `"identity.update_profile"` and verifies the newly signed profile offline.
    pub async fn update_profile(
        &self,
        patch: &IdentityProfilePatch,
    ) -> Result<SignedIdentityProfile> {
        let payload = serde_json::to_value(patch).map_err(|err| {
            GatewayError::Codec(format!("serialize IdentityProfilePatch failed: {err}"))
        })?;
        // Suppress automatic post-RPC `/v1/identity` sync because we fetch once immediately below
        // to obtain the verified KERI `IdentityLog` for offline profile signature verification.
        let resp = self
            .0
            .control_inner(
                "identity.update_profile",
                payload,
                crate::client::ControlCallMeta::default(),
                false,
                self.0.config.request_timeout,
            )
            .await?;
        let payload = super::unwrap_control_response("identity.update_profile", resp)?;
        let signed: SignedIdentityProfile =
            decode_field("identity.update_profile", payload, "profile")?;

        let snapshot = self.fetch_snapshot_unrecorded(false).await?;
        let verified_log = verify_identity_log(&snapshot.log)
            .map_err(|err| GatewayError::IdentityVerification(err.to_string()))?;
        verify_signed_profile(&verified_log, &signed)
            .map_err(|err| GatewayError::IdentityVerification(err.to_string()))?;
        self.0.record_verified_profile(&signed);
        Ok(signed)
    }

    async fn fetch_snapshot_unrecorded(&self, verify_challenge: bool) -> Result<IdentitySnapshot> {
        let nonce = verify_challenge.then(generate_random_nonce);
        let path = nonce.as_deref().map_or_else(
            || PATH_IDENTITY.to_owned(),
            |n| format!("{PATH_IDENTITY}?nonce={n}"),
        );
        let bytes = self.0.get_public_bytes(&path).await?;
        let snapshot: IdentitySnapshot = serde_json::from_slice(&bytes).map_err(|err| {
            GatewayError::Codec(format!("decode /v1/identity response failed: {err}"))
        })?;
        verify_snapshot_or_mismatch(
            &snapshot,
            self.0.config.expected_machine_id.as_ref(),
            nonce.as_deref(),
        )?;
        Ok(snapshot)
    }

    /// Produces a domain-separated HSM Ed25519 signature over `req` bound to the caller's
    /// server-authoritative `SourceId` via Control Plane `"identity.sign"`.
    pub async fn sign(&self, req: &IdentitySignRequest) -> Result<IdentitySignature> {
        let payload = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize IdentitySignRequest failed: {err}"))
        })?;
        let resp = self.0.control_ok("identity.sign", payload).await?;
        decode_value("identity.sign", resp)
    }
}

/// Zero-cost borrowed sub-client for single-use pairing ticket management (`pair.*`).
#[derive(Debug, Clone, Copy)]
pub struct PairingApi<'a>(pub(super) &'a OMachineClient);

impl PairingApi<'_> {
    /// Creates a short-lived single-use pairing ticket via Control Plane `"pair.create"`.
    pub async fn create(&self, req: &CreatePairingRequest) -> Result<CreatedPairingTicket> {
        let payload = serde_json::to_value(req).map_err(|err| {
            GatewayError::Codec(format!("serialize CreatePairingRequest failed: {err}"))
        })?;
        let resp = self.0.control_ok("pair.create", payload).await?;
        decode_value("pair.create", resp)
    }

    /// Lists currently active unredeemed pairing tickets via Control Plane `"pair.list"`.
    pub async fn list(&self) -> Result<Vec<PairingTicketSummary>> {
        let resp = self.0.control_ok("pair.list", json!({})).await?;
        decode_field("pair.list", resp, "tickets")
    }

    /// Revokes an unredeemed pairing ticket by `ticket_id` via Control Plane `"pair.revoke"`.
    pub async fn revoke(&self, ticket_id: &str) -> Result<bool> {
        let resp = self
            .0
            .control_ok("pair.revoke", json!({ "ticket_id": ticket_id }))
            .await?;
        decode_field("pair.revoke", resp, "revoked")
    }
}

impl OMachineClient {
    /// Parses a compact `om://p/<base64url>` QR URI, redeems it directly against the server,
    /// offline-verifies the KERI `IdentityLog` and live challenge proof against `ticket.machine_id`,
    /// and returns a ready-to-use [`PairedClient`].
    pub async fn pair_from_uri(uri: &str, options: PairOptions) -> Result<PairedClient> {
        let ticket = PairingTicket::from_uri(uri)
            .map_err(|err| GatewayError::InvalidArgument(err.to_string()))?;
        Self::pair(&ticket, options).await
    }

    /// Redeems a [`PairingTicket`] directly against the server, racing candidate endpoints if
    /// needed, offline-verifying `MachineId` + Ed25519 challenge signature, and constructing a
    /// pinned [`OMachineClient`].
    pub async fn pair(ticket: &PairingTicket, options: PairOptions) -> Result<PairedClient> {
        let connect_timeout = Duration::from_secs(15);
        let request_timeout = Duration::from_secs(60);
        let allow_insecure_http = options.allow_insecure_http;
        let iroh_relay_mode = options.iroh_relay_mode;
        let iroh_relay_urls = options.iroh_relay_urls;
        let transport = Arc::new(ClientTransport::new(
            connect_timeout,
            request_timeout,
            iroh_relay_mode,
            iroh_relay_urls.clone(),
        )?);
        let pool = Arc::new(EndpointPool::new_with_policy(
            &ticket.endpoints,
            transport,
            allow_insecure_http,
        )?);

        // Always verify `ticket.machine_id` via unauthenticated `/healthz` BEFORE transmitting the
        // secret single-use pairing code (even for single-endpoint tickets).
        let target_endpoint = pool
            .ensure_verified_active(Some(&ticket.machine_id), connect_timeout)
            .await?;
        ensure_endpoint_transport_allowed(&target_endpoint, allow_insecure_http)?;

        let client_nonce = generate_random_nonce();
        let req_body = Bytes::from(
            serde_json::to_vec(&PairingRedeemRequest {
                code: ticket.code.clone(),
                client_nonce: client_nonce.clone(),
                device_label: options.device_label,
                device_kind: options.device_kind,
                source_id: options.source_id,
            })
            .map_err(|err| {
                GatewayError::Codec(format!("serialize PairingRedeemRequest failed: {err}"))
            })?,
        );

        let mut req = HttpRequestSpec::post(PATH_PAIR_REDEEM, HttpRequestBody::Bytes(req_body));
        req.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let resp = pool
            .transport()
            .send_handshake(&target_endpoint, req)
            .await?;
        let resp = check_http_response(resp)?;
        let redeemed: PairingRedeemResponse =
            serde_json::from_slice(&resp.body).map_err(|err| {
                GatewayError::Codec(format!("decode PairingRedeemResponse failed: {err}"))
            })?;

        verify_snapshot_or_mismatch(
            &redeemed.identity,
            Some(&ticket.machine_id),
            Some(&client_nonce),
        )?;

        pool.merge_endpoints(
            &redeemed.identity.profile.profile.endpoints,
            allow_insecure_http,
        );
        let merged_endpoints = pool.endpoints_snapshot();
        let profile_ver = redeemed.identity.profile.profile.version;
        let mut cfg = ClientConfig::with_endpoints(merged_endpoints, redeemed.token.clone());
        cfg.expected_machine_id = Some(redeemed.identity.machine_id.clone());
        cfg.allow_insecure_http = allow_insecure_http;
        cfg.known_profile_version = profile_ver;
        cfg.iroh_relay_mode = iroh_relay_mode;
        cfg.iroh_relay_urls = iroh_relay_urls;

        let client = Self {
            endpoints: pool,
            config: Arc::new(cfg),
            known_profile_version: Arc::new(AtomicU64::new(profile_ver)),
            profile_update_lock: Arc::new(Mutex::new(())),
            identity_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_failed_sync: Arc::new(Mutex::new(None)),
        };
        Ok(PairedClient {
            client,
            machine_id: redeemed.identity.machine_id.clone(),
            token: redeemed.token,
            token_id: redeemed.token_id,
            source_id: redeemed.source_id,
            label: redeemed.label,
            planes: redeemed.planes,
            extension: redeemed.extension,
            identity: redeemed.identity,
        })
    }
}

fn generate_random_nonce() -> String {
    let mut bytes = [0_u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    format!("om_nonce_{}", URL_SAFE_NO_PAD.encode(bytes))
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
