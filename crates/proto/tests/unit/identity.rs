// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit and golden contract tests for [`MachineId`], [`IdentityProfilePatch`], and [`PairingTicket`].

use proto::identity::{
    FieldPatch, IdentityProfilePatch, IdentitySignRequest, MAX_IDENTITY_SIGN_BYTES,
    is_valid_sign_purpose,
};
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
    assert_eq!(PlaneAccess::EXTENSION.to_string(), "control,extension");

    // Empty JSON object deserializes into an open full-peer pairing request.
    let open: CreatePairingRequest = serde_json::from_value(json!({}))?;
    assert_eq!(open, CreatePairingRequest::full_peer());
    assert_eq!(open.planes, PlaneAccess::FULL);
    assert!(open.source_id.is_none());
    assert!(open.extension.is_none());

    // Scoped extension pairing request round-trips with canonical ext:<id> and PlaneAccess::EXTENSION.
    let perms = proto::ExtensionPermissions::minimal(proto::ExtensionId::new("robot")?);
    let scoped = CreatePairingRequest::extension(perms.clone());
    assert_eq!(
        scoped.source_id.as_ref().map(proto::SourceId::as_str),
        Some("ext:robot")
    );
    assert_eq!(scoped.planes, PlaneAccess::EXTENSION);
    assert_eq!(scoped.extension, Some(perms));
    let roundtrip: CreatePairingRequest = serde_json::from_value(serde_json::to_value(&scoped)?)?;
    assert_eq!(roundtrip, scoped);

    // Unknown fields are rejected strictly (`#[serde(deny_unknown_fields)]`).
    assert!(serde_json::from_value::<PlaneAccess>(json!({ "unknown": true })).is_err());
    Ok(())
}

#[test]
fn identity_sign_request_validates_purpose_size_and_rejects_unknown_fields() -> TestResult {
    assert!(is_valid_sign_purpose("peer.envelope"));
    assert!(is_valid_sign_purpose("p2p_v1-cert.2"));
    assert!(!is_valid_sign_purpose(""));
    assert!(!is_valid_sign_purpose("BadPurpose"));
    assert!(!is_valid_sign_purpose("has space"));

    let req = IdentitySignRequest::from_bytes("peer.envelope", b"hello-p2p");
    let (purpose, decoded) = req.decode_validated().map_err(std::io::Error::other)?;
    assert_eq!(purpose, "peer.envelope");
    assert_eq!(decoded, b"hello-p2p");

    let oversized = IdentitySignRequest::from_bytes(
        "peer.envelope",
        &vec![0xAA_u8; MAX_IDENTITY_SIGN_BYTES + 1],
    );
    assert!(oversized.decode_validated().is_err());

    let bad_purpose = IdentitySignRequest::from_bytes("UpperCase", b"ok");
    assert!(bad_purpose.decode_validated().is_err());

    let bad_b64 = IdentitySignRequest {
        purpose: "peer.envelope".to_owned(),
        payload_b64: "!!!not-base64!!!".to_owned(),
    };
    assert!(bad_b64.decode_validated().is_err());

    assert!(
        serde_json::from_value::<IdentitySignRequest>(json!({
            "purpose": "peer.envelope",
            "payload_b64": "",
            "extra": true
        }))
        .is_err()
    );
    Ok(())
}

#[cfg(feature = "verify")]
#[test]
fn verify_identity_signature_checks_domain_source_purpose_payload_and_key_seq() -> TestResult {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signer as _, SigningKey};
    use proto::SourceId;
    use proto::identity::IdentitySignature;
    use proto::identity::verify::{
        VerifiedIdentity, canonical_source_sign_bytes, verify_identity_signature,
    };
    use sha2::{Digest as _, Sha256};

    let signing_key = SigningKey::from_bytes(&[0x19_u8; 32]);
    let pub_bytes = signing_key.verifying_key().to_bytes();
    let machine_id = MachineId::from_sha256_bytes(&Sha256::digest(pub_bytes).into());
    let verified = VerifiedIdentity {
        machine_id: machine_id.clone(),
        active_seq: 2,
        active_signing_key: pub_bytes,
        next_key_hash: [0x22_u8; 32],
    };

    let source_id = SourceId::new("ext:peer")?;
    let payload = b"{\"msg\":\"hello\"}";
    let digest: [u8; 32] = Sha256::digest(payload).into();
    let canonical = canonical_source_sign_bytes(
        &machine_id,
        2,
        &source_id,
        "peer.envelope",
        &digest,
        1_700_000_000_000,
    );
    let sig = signing_key.sign(&canonical);
    let signed = IdentitySignature {
        machine_id: machine_id.clone(),
        key_seq: 2,
        source_id: source_id.clone(),
        purpose: "peer.envelope".to_owned(),
        payload_sha256: URL_SAFE_NO_PAD.encode(digest),
        signed_at: 1_700_000_000_000,
        signature: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
    };

    verify_identity_signature(&verified, &signed, &source_id, "peer.envelope", payload)?;

    // Tampered payload, wrong source_id, wrong purpose, and stale key_seq must all fail.
    assert!(
        verify_identity_signature(&verified, &signed, &source_id, "peer.envelope", b"tampered")
            .is_err()
    );
    let other_source = SourceId::new("ext:spoof")?;
    assert!(
        verify_identity_signature(&verified, &signed, &other_source, "peer.envelope", payload)
            .is_err()
    );
    assert!(
        verify_identity_signature(&verified, &signed, &source_id, "peer.other", payload).is_err()
    );
    let mut rotated = verified;
    rotated.active_seq = 3;
    assert!(
        verify_identity_signature(&rotated, &signed, &source_id, "peer.envelope", payload).is_err()
    );
    Ok(())
}

#[test]
fn pairing_v1_budgets_the_encoded_address_and_preserves_all_relay_hints() -> TestResult {
    use proto::IrohEndpointUri;
    use proto::pairing::prepare_pairing_endpoints;

    let id = "b".repeat(proto::IROH_ENDPOINT_ID_HEX_LEN);
    let relay = |n: usize| {
        format!(
            "https://{}.{}.{}.test",
            "a".repeat(60),
            "b".repeat(60),
            "c".repeat(n)
        )
    };
    let exact = IrohEndpointUri::new(&id, [relay(42)])?.to_canonical_string();
    assert_eq!(exact.len(), 255);
    assert_eq!(
        prepare_pairing_endpoints(std::slice::from_ref(&exact))?,
        [exact]
    );
    let too_long = IrohEndpointUri::new(&id, [relay(43)])?.to_canonical_string();
    assert_eq!(too_long.len(), 256);
    assert!(prepare_pairing_endpoints(&[too_long]).is_err());

    let relays: Vec<_> = (0..4)
        .map(|index| format!("https://{}-{index}.test", "a".repeat(25)))
        .collect();
    let combined = IrohEndpointUri::new(&id, relays.clone())?.to_canonical_string();
    assert_eq!(combined.len(), 259);
    let https = format!("https://{}", "a".repeat(255));
    let mixed = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id: MachineId::from_sha256_bytes(&[7; 32]),
        endpoints: prepare_pairing_endpoints(&[https.clone(), combined.clone()])?,
        code: "one-use".to_owned(),
        expires_at: 1_800_000_000_000,
    };
    assert_eq!(PairingTicket::from_uri(&mixed.to_uri()?)?, mixed);
    let mut hints = Vec::new();
    for endpoint in &mixed.endpoints[1..] {
        let parsed = IrohEndpointUri::parse(endpoint)?;
        assert_eq!(parsed.endpoint_id, id);
        hints.extend(parsed.relay_urls);
    }
    assert_eq!(hints, relays);
    let direct = mixed
        .direct_only()
        .ok_or("missing direct compatibility ticket")?;
    assert_eq!(direct.code, mixed.code);
    assert_eq!(direct.expires_at, mixed.expires_at);
    assert_eq!(direct.endpoints, [https]);
    let mut oversized = vec!["https://example.test".to_owned(); 254];
    oversized.push(combined);
    assert!(prepare_pairing_endpoints(&oversized).is_err());
    Ok(())
}
