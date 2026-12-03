// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit and golden contract tests for [`MachineId`], [`IdentityProfilePatch`], and [`PairingTicket`].

use proto::identity::{
    FieldPatch, IdentityProfilePatch, PAIRING_TICKET_VERSION, PAIRING_URI_PREFIX,
    PairingRedeemRequest, PairingTicket, PairingUriError,
};
use proto::{IdError, MACHINE_ID_PREFIX, MachineId};
use serde_json::json;

use crate::TestResult;

#[test]
fn machine_id_derives_52_char_lowercase_base32_and_validates_strictly() -> TestResult {
    let digest = [0xAB_u8; 32];
    let id = MachineId::from_sha256_bytes(&digest);
    assert!(id.as_str().starts_with(MACHINE_ID_PREFIX));
    assert_eq!(id.as_str().len(), MACHINE_ID_PREFIX.len() + 52);

    // Valid round-trip via `MachineId::new` and serde.
    let parsed = MachineId::new(id.as_str())?;
    assert_eq!(parsed, id);
    let json_val = serde_json::to_value(&id)?;
    let back: MachineId = serde_json::from_value(json_val)?;
    assert_eq!(back, id);

    // Reject empty, wrong prefix, wrong length, uppercase, or non-base32 digits ('0', '1', '8', '9').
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
    };
    let debug_redeem = format!("{redeem:?}");
    assert!(!debug_redeem.contains("secret-redeem-code"));
    assert!(debug_redeem.contains("[REDACTED]"));

    // Invalid prefix & unsupported version fail cleanly.
    assert_eq!(
        PairingTicket::from_uri("https://example.com"),
        Err(PairingUriError::InvalidPrefix)
    );
    let mut bad_ver = ticket;
    bad_ver.version = 99;
    assert_eq!(
        bad_ver.to_uri(),
        Err(PairingUriError::UnsupportedVersion(99))
    );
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
