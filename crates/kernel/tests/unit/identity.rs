// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for KERI-inspired Ed25519 self-certifying identity, pre-rotation recovery,
//! signed mutable profiles, live challenge proofs, and secret zeroization/redaction.

use kernel::KernelError;
use kernel::identity::{
    RecoveryKey, SigningKeySecret, generate_identity, rotate_identity, sign_challenge,
    sign_profile, verify_challenge_proof, verify_identity_log, verify_identity_snapshot,
    verify_signed_profile,
};
use proto::identity::{IdentityProfile, IdentitySnapshot, KeyEventKind};

use crate::TestResult;

#[test]
fn inception_and_multi_step_pre_rotation_preserve_machine_id_and_reject_forgeries() -> TestResult {
    let created = generate_identity(
        1_700_000_000_000,
        Some("Eric's O-Machine".to_owned()),
        Some("eric.dev".to_owned()),
        vec!["https://agent.eric.dev".to_owned()],
    );

    // 1. Fresh genesis identity log & profile verify cleanly offline.
    let v0 = verify_identity_log(&created.log)?;
    assert_eq!(v0.machine_id, created.log.machine_id);
    assert_eq!(v0.active_seq, 0);
    assert_eq!(
        v0.active_signing_key,
        created.signing_key.public_key_bytes()
    );
    verify_signed_profile(&v0, &created.profile)?;

    // 2. Recovery key string round-trip & secret Debug redaction.
    let rec_str = created.recovery_key.to_recovery_string();
    assert!(rec_str.starts_with("om-rec-"));
    let parsed_rec = RecoveryKey::from_recovery_string(&rec_str)?;
    assert_eq!(
        parsed_rec.public_key_bytes(),
        created.recovery_key.public_key_bytes()
    );
    assert!(!format!("{:?}", created.recovery_key).contains(&rec_str));
    assert!(format!("{:?}", created.signing_key).contains("[REDACTED]"));

    // 3. Wrong recovery key (e.g., attacker who stole ONLY the hot signing key) CANNOT rotate!
    let wrong_rec = RecoveryKey::from_bytes(*created.signing_key.as_bytes());
    let forged = rotate_identity(&created.log, &wrong_rec, 1_700_000_010_000);
    assert!(matches!(forged, Err(KernelError::Unauthorized(_))));

    // 4. Legitimate offline recovery key rotates hot key (`seq = 1`) WITHOUT changing MachineId!
    let rot1 = rotate_identity(&created.log, &parsed_rec, 1_700_000_020_000)?;
    assert_eq!(rot1.log.machine_id, created.log.machine_id);
    let v1 = verify_identity_log(&rot1.log)?;
    assert_eq!(v1.machine_id, v0.machine_id);
    assert_eq!(v1.active_seq, 1);
    assert_ne!(v1.active_signing_key, v0.active_signing_key);
    assert_eq!(v1.active_signing_key, rot1.signing_key.public_key_bytes());

    // Old hot-key signature on profile is now rejected under v1!
    assert!(matches!(
        verify_signed_profile(&v1, &created.profile),
        Err(KernelError::Unauthorized(_))
    ));

    // Re-signing profile with new hot key verifies cleanly.
    let updated_profile = sign_profile(
        &rot1.signing_key,
        IdentityProfile {
            machine_id: v1.machine_id.clone(),
            version: 2,
            display_name: Some("Emily".to_owned()),
            handle: Some("emily.eric.dev".to_owned()),
            endpoints: vec!["https://emily.eric.dev".to_owned()],
            updated_at: 1_700_000_025_000,
        },
    );
    verify_signed_profile(&v1, &updated_profile)?;

    // 5. Second consecutive rotation (`seq = 2`) using the fresh pre-committed recovery key!
    let rot2 = rotate_identity(&rot1.log, &rot1.recovery_key, 1_700_000_030_000)?;
    let v2 = verify_identity_log(&rot2.log)?;
    assert_eq!(v2.machine_id, v0.machine_id);
    assert_eq!(v2.active_seq, 2);

    // 6. Tampering with any field in the hash chain fails verification immediately.
    let mut tampered = rot2.log;
    if let Some(ev) = tampered.events.get_mut(1)
        && let KeyEventKind::Rotate {
            ref mut signing_key,
            ..
        } = ev.kind
    {
        *signing_key = SigningKeySecret::generate().public_key_b64();
    }
    assert!(matches!(
        verify_identity_log(&tampered),
        Err(KernelError::Unauthorized(_))
    ));
    Ok(())
}

#[test]
fn live_challenge_proof_and_snapshot_verify_and_detect_nonce_or_id_mismatch() -> TestResult {
    let created = generate_identity(1_700_000_000_000, None, None, Vec::new());
    let verified = verify_identity_log(&created.log)?;
    let proof = sign_challenge(
        &created.signing_key,
        created.log.machine_id.clone(),
        "nonce-abc-123",
        1_700_000_001_000,
    );
    verify_challenge_proof(&verified, "nonce-abc-123", &proof)?;

    // Wrong nonce must fail!
    assert!(matches!(
        verify_challenge_proof(&verified, "different-nonce", &proof),
        Err(KernelError::Unauthorized(_))
    ));

    let snap = IdentitySnapshot {
        machine_id: created.log.machine_id.clone(),
        log: created.log,
        profile: created.profile,
        proof: Some(proof),
    };
    verify_identity_snapshot(&snap, Some(&verified.machine_id), Some("nonce-abc-123"))?;

    // Wrong pinned expected_machine_id must fail!
    let other = generate_identity(1_700_000_000_500, None, None, Vec::new());
    assert!(matches!(
        verify_identity_snapshot(&snap, Some(&other.log.machine_id), Some("nonce-abc-123")),
        Err(KernelError::Unauthorized(_))
    ));
    Ok(())
}
