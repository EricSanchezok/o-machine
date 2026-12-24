// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Paired O-Machine server profiles, connectivity posture, and onboarding request contracts.

use std::fmt;

use proto::{ConnectionTransport, PlaneAccess};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Default lifetime (5 minutes) for single-use pairing tickets minted from Homie.
pub const DEFAULT_PAIRING_TICKET_TTL_SECS: u64 = 300;
/// Minimum allowed pairing ticket lifetime (`10 seconds`, matching `oms` Control Plane bounds).
pub const MIN_PAIRING_TICKET_TTL_SECS: u64 = 10;
/// Maximum allowed pairing ticket lifetime (`24 hours`, matching `oms` Control Plane bounds).
pub const MAX_PAIRING_TICKET_TTL_SECS: u64 = 86_400;

/// High-level connectivity posture of Homie relative to its active paired `oms` server.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// No O-Machine server has been paired yet.
    #[default]
    Unpaired,
    /// Connected to `oms` Data and Signal planes.
    Connected,
    /// Temporarily disconnected and retrying with exponential backoff.
    Reconnecting,
    /// Explicitly offline or stopped after a non-retryable auth/revocation failure.
    Offline,
}

/// Live transport path carrying traffic to the active O-Machine server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MachineConnectionTransport {
    /// Direct HTTPS/WSS transport over TCP/TLS.
    DirectHttps,
    /// Direct plaintext HTTP/WS transport (loopback or explicit opt-in).
    DirectHttp,
    /// End-to-end encrypted direct QUIC P2P transport over Iroh.
    IrohDirect,
    /// End-to-end encrypted QUIC transport routed through an Iroh relay.
    IrohRelayed,
}

impl From<ConnectionTransport> for MachineConnectionTransport {
    fn from(transport: ConnectionTransport) -> Self {
        match transport {
            ConnectionTransport::DirectHttps => Self::DirectHttps,
            ConnectionTransport::DirectHttp => Self::DirectHttp,
            ConnectionTransport::IrohDirect => Self::IrohDirect,
            ConnectionTransport::IrohRelayed => Self::IrohRelayed,
        }
    }
}

/// Non-secret summary of the three-plane permissions granted to a paired device or ticket.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MachinePlaneAccess {
    /// Permits Data Plane conversation and event streaming (`WS /v1/data`).
    pub data: bool,
    /// Permits Control Plane management operations (`POST /v1/control`, including pairing).
    pub control: bool,
    /// Permits Extension Plane attachment (`WS /v1/ext`).
    pub extension: bool,
}

impl From<PlaneAccess> for MachinePlaneAccess {
    fn from(planes: PlaneAccess) -> Self {
        Self {
            data: planes.data,
            control: planes.control,
            extension: planes.extension,
        }
    }
}

/// Non-secret summary of a paired O-Machine server profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MachineSummary {
    /// Local profile alias (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`).
    pub name: String,
    /// Optional user-assigned local UTF-8 nickname (takes display precedence over server name/IP).
    pub label: Option<String>,
    /// Verified immutable KERI `MachineId` (empty only if unverified direct-connect fallback).
    pub machine_id: String,
    /// Primary server endpoint URL.
    pub endpoint: String,
    /// Bound `SourceId` for Homie on this server.
    pub source_id: String,
    /// Optional human-readable server display name from the verified identity profile.
    pub display_name: Option<String>,
    /// Three-plane permissions granted to Homie on this server.
    pub planes: MachinePlaneAccess,
    /// Whether this server is the active connection target.
    pub active: bool,
}

/// Snapshot of Homie's paired server fleet and active connection status.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct MachineSnapshot {
    /// Opaque lifetime of the active session. A reconnect rotates it even on the same machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<String>,
    /// Local lifetime of mounted answers. Only a reconnect with unchanged
    /// pairing credentials and permissions can retain this identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub answer_session: Option<String>,
    /// Active connection state.
    pub connection: ConnectionState,
    /// Live Data connection path, or `None` when disconnected or the path is unknown.
    #[serde(default)]
    pub transport: Option<MachineConnectionTransport>,
    /// Name of the active paired machine profile, if any.
    pub active_machine: Option<String>,
    /// Ordered list of paired O-Machine server profiles.
    pub machines: Vec<MachineSummary>,
    /// Optional concise connectivity or authentication diagnostic.
    pub last_error: Option<String>,
}

/// Input payload to pair Homie using an `om://p/...` QR/ticket URI.
///
/// Implements manual redacted [`fmt::Debug`] so pairing tickets never appear in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PairMachineInput {
    /// Compact `om://p/<base64url>` pairing URI generated by `oms` or `om pair create`.
    pub pairing_uri: String,
    /// Optional local profile alias (derived automatically if omitted).
    pub machine_name: Option<String>,
    /// Optional user-assigned local UTF-8 display nickname.
    #[serde(default)]
    pub label: Option<String>,
    /// Optional human-readable device label persisted on `oms` (defaults to `"Homie"`).
    pub device_label: Option<String>,
    /// Explicitly permit non-loopback plaintext `http://`/`ws://` endpoints.
    #[serde(default)]
    pub allow_insecure_http: bool,
}

impl fmt::Debug for PairMachineInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairMachineInput")
            .field("pairing_uri", &"[REDACTED]")
            .field("machine_name", &self.machine_name)
            .field("label", &self.label)
            .field("device_label", &self.device_label)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

/// Input payload to connect directly using an endpoint URL and an existing bearer token.
///
/// Implements manual redacted [`fmt::Debug`] so bearer secrets never appear in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DirectConnectInput {
    /// HTTP(S) endpoint URL of the O-Machine server.
    pub endpoint: String,
    /// Authenticated bearer token (`om1_...`).
    pub token: String,
    /// Optional local profile alias (derived automatically if omitted).
    pub machine_name: Option<String>,
    /// Optional user-assigned local UTF-8 display nickname.
    #[serde(default)]
    pub label: Option<String>,
    /// Explicitly permit non-loopback plaintext `http://`/`ws://` endpoints.
    #[serde(default)]
    pub allow_insecure_http: bool,
}

impl fmt::Debug for DirectConnectInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectConnectInput")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .field("machine_name", &self.machine_name)
            .field("label", &self.label)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
    }
}

/// Input payload to set or clear the local user-assigned display nickname for a paired server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct RenameMachineInput {
    /// Local profile key identifying the paired server.
    pub name: String,
    /// New UTF-8 nickname (`None` or empty string clears the nickname and falls back to IP/name).
    pub label: Option<String>,
}

/// Permission preset selected when minting a single-use pairing ticket from Homie.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PairingAccessPreset {
    /// Full three-plane personal device access (`data + control + extension`).
    #[default]
    Full,
    /// Conversational Data-Plane-only access (`data` only).
    DataOnly,
    /// Administrative Control-Plane-only access (`control` only).
    ControlOnly,
}

impl PairingAccessPreset {
    /// Maps this preset to the authoritative [`PlaneAccess`] mask sent to `pair.create`.
    #[must_use]
    pub const fn to_plane_access(self) -> PlaneAccess {
        match self {
            Self::Full => PlaneAccess::FULL,
            Self::DataOnly => PlaneAccess::DATA_ONLY,
            Self::ControlOnly => PlaneAccess::CONTROL_ONLY,
        }
    }
}

/// Input payload to mint a short-lived, single-use pairing ticket for the active O-Machine server.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct CreatePairingTicketInput {
    /// Permission preset granted to the joining device (`full` by default).
    #[serde(default)]
    pub access_preset: PairingAccessPreset,
    /// Optional ticket lifetime in seconds (`10..=86400`; defaults to `300`).
    #[ts(type = "number | null")]
    pub ttl_secs: Option<u64>,
    /// Optional human-readable note identifying the intended joining device (e.g. `"iPhone"`).
    pub label: Option<String>,
}

/// Alternate rendering of a mixed ticket for clients that only support HTTP(S).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct DirectPairingCode {
    /// Same single-use code and expiry as the original ticket, with only direct endpoints.
    pub pairing_uri: String,
    /// Side length of the direct-only QR matrix in modules.
    pub qr_module_count: u32,
    /// SVG path for the direct-only QR matrix.
    pub qr_svg_path: String,
}

impl fmt::Debug for DirectPairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectPairingCode")
            .field("pairing_uri", &"[REDACTED]")
            .field("qr_module_count", &self.qr_module_count)
            .field("qr_svg_path", &"[REDACTED]")
            .finish()
    }
}

/// Newly minted single-use pairing ticket with deterministic SVG QR vector geometry.
///
/// Implements manual redacted [`fmt::Debug`] so neither the `om://p/...` secret URI nor the
/// encoded QR vector geometry can leak into diagnostic logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct IssuedPairingTicket {
    /// Server-assigned ticket identifier usable for revocation prior to redemption.
    pub ticket_id: String,
    /// Compact single-use `om://p/<base64url>` pairing URI ready to copy or share.
    pub pairing_uri: String,
    /// Square QR matrix side length in modules (excluding outer quiet zone).
    pub qr_module_count: u32,
    /// Deterministic SVG `<path d="...">` drawing every dark QR module on `[0..qr_module_count]`.
    pub qr_svg_path: String,
    /// Direct-only rendering for older clients, present only for mixed tickets.
    #[serde(default)]
    pub direct_only: Option<DirectPairingCode>,
    /// Pinned cryptographic `MachineId` encoded in the ticket.
    pub machine_id: String,
    /// Candidate server endpoints embedded in the ticket.
    pub endpoints: Vec<String>,
    /// Granted three-plane authorization summary.
    pub planes: MachinePlaneAccess,
    /// Optional human-readable device note attached to the ticket.
    pub label: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub created_at_ms: i64,
    /// Expiration timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}

impl fmt::Debug for IssuedPairingTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedPairingTicket")
            .field("ticket_id", &self.ticket_id)
            .field("pairing_uri", &"[REDACTED]")
            .field("qr_module_count", &self.qr_module_count)
            .field("qr_svg_path", &"[REDACTED]")
            .field("direct_only", &self.direct_only)
            .field("machine_id", &self.machine_id)
            .field("endpoints", &self.endpoints)
            .field("planes", &self.planes)
            .field("label", &self.label)
            .field("created_at_ms", &self.created_at_ms)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Non-secret metadata for an active unredeemed pairing ticket on the active server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairingTicket {
    /// Unique identifier used to revoke this ticket before redemption.
    pub ticket_id: String,
    /// Optional human-readable device note recorded when the ticket was created.
    pub label: Option<String>,
    /// Optional pinned `SourceId` (`None` means open peer ticket).
    pub source_id: Option<String>,
    /// Granted three-plane authorization summary.
    pub planes: MachinePlaneAccess,
    /// Optional scoped extension ID when this ticket was issued for a least-privilege extension.
    pub extension_id: Option<String>,
    /// Creation timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub created_at_ms: i64,
    /// Expiration timestamp in Unix epoch milliseconds.
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}
