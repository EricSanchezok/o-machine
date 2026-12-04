// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit and golden contract tests for [`MachineId`], [`IdentityProfilePatch`], and [`PairingTicket`].

use proto::identity::{FieldPatch, IdentityProfilePatch};
use proto::pairing::{
    CreatePairingRequest, PAIRING_TICKET_VERSION, PAIRING_URI_PREFIX, PairingRedeemRequest,
    PairingTicket, PairingUriError,
};
use proto::{IdError, MACHINE_ID_PREFIX, MachineId, PlaneAccess};
use serde_json::json;

use crate::TestResult;

#[test]
fn machine_id_derives_52_char_lowercase_base32_and_validates_strictly() -> TestResult {
    let digest = [0xAB_u8; 32];
    let id = MachineId::from_sha256_bytes(&digest);
    assert!(id.as_str().starts_with(MACHINE_ID_PREFIX));
    assert_eq!(id.as_str().len(), MACHINE_ID_PREFIX.len() + 52);
    assert_eq!(id.to_sha256_bytes(), digest);

    // Valid round-trip via `MachineId::new` and serde.
    let parsed = MachineId::new(id.as_str())?;
    assert_eq!(parsed, id);
    let json_val = serde_json::to_value(&id)?;
    let back: MachineId = serde_json::from_value(json_val)?;
    assert_eq!(back, id);

    // Reject empty, wrong prefix, wrong length, uppercase, non-base32 digits, or non-canonical padding.
    assert_eq!(MachineId::new("   "), Err(IdError::Empty));
    assert!(matches!(
        MachineId::new("om2_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        Err(IdError::InvalidFormat(_))
    ));
    assert!(matches!(
        MachineId::new("om1_short"),
        Err(IdError::InvalidFormat(_))
    ));
    assert!(matches!(
        MachineId::new("om1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        Err(IdError::InvalidFormat(_))
    ));
    assert!(matches!(
        MachineId::new("om1_0189aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        Err(IdError::InvalidFormat(_))
    ));
    // 52nd char 'b' has non-zero low 4 bits (padding bits must be zero).
    assert!(matches!(
        MachineId::new("om1_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"),
        Err(IdError::InvalidFormat(_))
    ));
    Ok(())
}

#[test]
fn pairing_ticket_uri_round_trips_and_redacts_secrets_in_debug() -> TestResult {
    let machine_id = MachineId::from_sha256_bytes(&[0x42_u8; 32]);
    let ticket = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id: machine_id.clone(),
        endpoints: vec![
            "http://192.168.1.50:8080".to_owned(),
            "https://agent.eric.dev".to_owned(),
        ],
        code: "super-secret-one-time-code".to_owned(),
        expires_at: 1_764_762_500_000,
    };

    let uri = ticket.to_uri()?;
    assert!(uri.starts_with(PAIRING_URI_PREFIX));
    let decoded = PairingTicket::from_uri(&uri)?;
    assert_eq!(decoded, ticket);

    // Debug formatting redacts single-use codes everywhere.
    let debug_ticket = format!("{ticket:?}");
    assert!(!debug_ticket.contains("super-secret-one-time-code"));
    assert!(debug_ticket.contains("[REDACTED]"));

    let redeem = PairingRedeemRequest {
        code: "secret-redeem-code".to_owned(),
        client_nonce: "nonce-123".to_owned(),
        device_label: Some("iPhone".to_owned()),
        device_kind: Some("ios".to_owned()),
        source_id: None,
    };
    let debug_redeem = format!("{redeem:?}");
    assert!(!debug_redeem.contains("secret-redeem-code"));
    assert!(debug_redeem.contains("[REDACTED]"));

    // Invalid prefix, corrupted binary frames, and unsupported version fail cleanly.
    assert_eq!(
        PairingTicket::from_uri("https://example.com"),
        Err(PairingUriError::InvalidPrefix)
    );
    assert!(matches!(
        PairingTicket::from_uri("om://p/AQ"),
        Err(PairingUriError::InvalidBinary(_))
    ));
    let mut bad_ver = ticket.clone();
    bad_ver.version = 99;
    assert_eq!(
        bad_ver.to_uri(),
        Err(PairingUriError::UnsupportedVersion(99))
    );

    // Standard 128-bit `om_pair_` single-endpoint ticket must stay compact (QR Version 5 <= 106 chars).
    let compact_ticket = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id,
        endpoints: vec!["http://127.0.0.1:8080".to_owned()],
        code: "om_pair_AQIDBAUGBwgJCgsMDQ4PEA".to_owned(),
        expires_at: 1_796_351_234_567,
    };
    let compact_uri = compact_ticket.to_uri()?;
    assert!(compact_uri.starts_with(PAIRING_URI_PREFIX));
    assert!(
        compact_uri.len() <= 106,
        "expected compact QR Version 5 URI <= 106 chars, got {} chars: {compact_uri}",
        compact_uri.len()
    );
    assert_eq!(PairingTicket::from_uri(&compact_uri)?, compact_ticket);
    Ok(())
}

#[test]
fn identity_profile_patch_distinguishes_omitted_null_and_value() -> TestResult {
    let empty: IdentityProfilePatch = serde_json::from_value(json!({}))?;
    assert_eq!(empty.display_name, FieldPatch::Unchanged);
    assert_eq!(empty.handle, FieldPatch::Unchanged);
    assert_eq!(empty.endpoints, None);

    let clear: IdentityProfilePatch = serde_json::from_value(json!({
        "display_name": null,
        "handle": "eric.dev",
        "endpoints": ["https://eric.dev"]
    }))?;
    assert_eq!(clear.display_name, FieldPatch::Clear);
    assert_eq!(clear.handle, FieldPatch::Set("eric.dev".to_owned()));
    assert_eq!(clear.endpoints, Some(vec!["https://eric.dev".to_owned()]));
    Ok(())
}

#[test]
fn plane_access_display_defaults_and_create_pairing_request_round_trip() -> TestResult {
    assert!(PlaneAccess::default().is_empty());
    assert_eq!(PlaneAccess::default().to_string(), "none");
    assert_eq!(PlaneAccess::FULL.to_string(), "data,control,extension");
    assert_eq!(PlaneAccess::DATA_ONLY.to_string(), "data");
    assert_eq!(PlaneAccess::CONTROL_ONLY.to_string(), "control");
    assert_eq!(PlaneAccess::EXTENSION_ONLY.to_string(), "extension");

    // Empty JSON object deserializes into an open full-peer pairing request.
    let open: CreatePairingRequest = serde_json::from_value(json!({}))?;
    assert_eq!(open, CreatePairingRequest::full_peer());
    assert_eq!(open.planes, PlaneAccess::FULL);
    assert!(open.source_id.is_none());

    // Legacy `capability` field and unknown fields are rejected strictly (pure single-track).
    assert!(serde_json::from_value::<PlaneAccess>(json!({ "capability": true })).is_err());
    assert!(serde_json::from_value::<PlaneAccess>(json!({ "unknown": true })).is_err());
    Ok(())
}
