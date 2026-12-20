// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::crypto::{Hint, OpaqueId, Receipt, Secret};

#[test]
fn received_hint_is_bound_to_one_installation_route_and_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let key = Secret::generate();
    let registration = OpaqueId::random();
    let other = OpaqueId::random();
    let receipt = Receipt {
        id: OpaqueId::random(),
        expires_at_ms: 100,
    };
    let wire = receipt.seal(registration, &key)?.encoded();
    assert_eq!(wire.len(), 112);
    assert_ne!(wire, receipt.seal(registration, &key)?.encoded());
    assert!(!wire.contains(&receipt.id.encoded()));
    let parsed = Hint::parse(&wire)?;
    assert_eq!(
        Receipt::open(&parsed, registration, &key, 99)?.id,
        receipt.id
    );
    assert!(Receipt::open(&parsed, other, &key, 99).is_err());
    assert!(Receipt::open(&parsed, registration, &Secret::generate(), 99).is_err());
    assert!(Receipt::open(&parsed, registration, &key, 100).is_err());
    let swapped = Hint::parse(&wire.replace(&registration.encoded(), &other.encoded()))?;
    assert!(Receipt::open(&swapped, other, &key, 99).is_err());
    let mut tampered = parsed;
    if let Hint::Notification { sealed, .. } = &mut tampered {
        sealed[40] ^= 1;
    }
    assert!(Receipt::open(&tampered, registration, &key, 99).is_err());
    Ok(())
}

#[test]
fn challenges_are_strictly_separate_and_malformed_payloads_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let registration = OpaqueId::random();
    let challenge = Secret::generate();
    let verifier = challenge.fingerprint();
    let wire = Hint::Challenge {
        registration,
        challenge,
    }
    .encoded();
    let parsed = Hint::parse(&wire)?;
    assert!(Receipt::open(&parsed, registration, &Secret::generate(), 0).is_err());
    assert!(matches!(parsed,Hint::Challenge{challenge,..} if challenge.matches(&verifier)));
    for input in [
        String::new(),
        format!("{wire}."),
        format!("{wire}="),
        wire.replace("c1.", "n1."),
        wire[..wire.len() - 1].to_owned(),
        "x".repeat(1024),
    ] {
        assert!(Hint::parse(&input).is_err());
    }
    Ok(())
}

#[test]
fn credentials_are_not_interchangeable() -> Result<(), Box<dyn std::error::Error>> {
    let secret = Secret::generate();
    let verifier = secret.fingerprint();
    assert!(Secret::parse(&secret.encoded())?.matches(&verifier));
    assert!(!Secret::parse(&verifier.encoded())?.matches(&verifier));
    assert!(!Secret::generate().matches(&verifier));
    Ok(())
}
