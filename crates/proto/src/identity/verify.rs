// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure stateless offline Ed25519 verification for KERI [`IdentityLog`],
//! [`SignedIdentityProfile`], [`IdentityChallengeProof`], and [`IdentitySnapshot`],
//! plus canonical domain-separated signing payload builders shared with `kernel::identity`.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use super::{
    IdentityChallengeProof, IdentityLog, IdentityProfile, IdentitySignature, IdentitySnapshot,
    KeyEvent, KeyEventKind, SignedIdentityProfile, is_valid_sign_purpose,
};
use crate::id::{MachineId, SourceId};

const DOMAIN_INCEPTION: &[u8] = b"omachine.id.inception.v1\0";
const DOMAIN_ROTATE: &[u8] = b"omachine.id.rotate.v1\0";
const DOMAIN_EVENT_HASH: &[u8] = b"omachine.id.event_hash.v1\0";
const DOMAIN_PROFILE: &[u8] = b"omachine.id.profile.v1\0";
const DOMAIN_CHALLENGE: &[u8] = b"omachine.id.challenge.v1\0";
const DOMAIN_SOURCE_SIGN: &[u8] = b"omachine.id.source_sign.v1\0";

/// Error returned during offline cryptographic identity verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityVerifyError {
    /// Input structure, sequence number, version, or base64url field is malformed.
    InvalidFormat(String),
    /// Cryptographic digest, key commitment, machine binding, nonce, or Ed25519 signature failed.
    Untrusted(String),
}

impl fmt::Display for IdentityVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) | Self::Untrusted(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for IdentityVerifyError {}

/// Verified cryptographic state produced after offline verification of an [`IdentityLog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// Verified self-certifying machine identifier.
    pub machine_id: MachineId,
    /// Currently active 32-byte Ed25519 online signing public key.
    pub active_signing_key: [u8; 32], // hygiene: allow-debug-secret (public Ed25519 verifying key)
    /// Sequence number of the latest verified key event.
    pub active_seq: u64,
    /// SHA-256 commitment to the next offline recovery public key.
    pub next_key_hash: [u8; 32],
}

struct VerifiedEventKeys {
    signing_key: [u8; 32],
    next_key_hash: [u8; 32],
    event_hash: [u8; 32],
}

/// Offline-verifies an entire hash-chained [`IdentityLog`] from `seq == 0` through the latest event.
pub fn verify_identity_log(log: &IdentityLog) -> Result<VerifiedIdentity, IdentityVerifyError> {
    let Some((first, rest)) = log.events.split_first() else {
        return Err(IdentityVerifyError::InvalidFormat(
            "identity log must contain at least an inception event".to_owned(),
        ));
    };

    let mut cur = verify_inception_event(&log.machine_id, first)?;
    let mut expected_seq: u64 = 1;

    for event in rest {
        cur = verify_rotate_event(event, expected_seq, &cur.event_hash, &cur.next_key_hash)?;
        expected_seq = expected_seq.saturating_add(1);
    }

    Ok(VerifiedIdentity {
        machine_id: log.machine_id.clone(),
        active_signing_key: cur.signing_key,
        active_seq: expected_seq - 1,
        next_key_hash: cur.next_key_hash,
    })
}

/// Offline-verifies that `signed_profile` belongs to `verified.machine_id` and carries a valid
/// strict Ed25519 signature under `verified.active_signing_key`.
pub fn verify_signed_profile(
    verified: &VerifiedIdentity,
    signed_profile: &SignedIdentityProfile,
) -> Result<(), IdentityVerifyError> {
    if signed_profile.profile.machine_id != verified.machine_id {
        return Err(IdentityVerifyError::Untrusted(format!(
            "profile machine_id '{}' does not match verified '{}'",
            signed_profile.profile.machine_id, verified.machine_id
        )));
    }
    if signed_profile.profile.version == 0 {
        return Err(IdentityVerifyError::InvalidFormat(
            "profile version must be >= 1".to_owned(),
        ));
    }
    let payload = canonical_profile_bytes(&signed_profile.profile);
    verify_ed25519_strict(
        &verified.active_signing_key,
        &payload,
        &signed_profile.signature,
        "profile",
    )
}

/// Offline-verifies a live [`IdentityChallengeProof`] against `verified` and `expected_nonce`.
pub fn verify_challenge_proof(
    verified: &VerifiedIdentity,
    expected_nonce: &str,
    proof: &IdentityChallengeProof,
) -> Result<(), IdentityVerifyError> {
    if proof.machine_id != verified.machine_id {
        return Err(IdentityVerifyError::Untrusted(format!(
            "challenge proof machine_id '{}' does not match verified '{}'",
            proof.machine_id, verified.machine_id
        )));
    }
    if proof.nonce != expected_nonce {
        return Err(IdentityVerifyError::Untrusted(
            "challenge proof nonce mismatch".to_owned(),
        ));
    }
    let payload = canonical_challenge_bytes(&proof.machine_id, &proof.nonce, proof.signed_at);
    verify_ed25519_strict(
        &verified.active_signing_key,
        &payload,
        &proof.signature,
        "challenge",
    )
}

/// Offline-verifies a domain-separated [`IdentitySignature`] against `verified`, checking
/// `machine_id`, active `key_seq`, authoritative `source_id`, `purpose`, `SHA-256(expected_payload)`,
/// and strict Ed25519 signature authenticity.
pub fn verify_identity_signature(
    verified: &VerifiedIdentity,
    signed: &IdentitySignature,
    expected_source_id: &SourceId,
    expected_purpose: &str,
    expected_payload: &[u8],
) -> Result<(), IdentityVerifyError> {
    if signed.machine_id != verified.machine_id {
        return Err(IdentityVerifyError::Untrusted(format!(
            "identity signature machine_id '{}' does not match verified '{}'",
            signed.machine_id, verified.machine_id
        )));
    }
    if signed.key_seq != verified.active_seq {
        return Err(IdentityVerifyError::Untrusted(format!(
            "identity signature key_seq {} does not match active key seq {}",
            signed.key_seq, verified.active_seq
        )));
    }
    if &signed.source_id != expected_source_id {
        return Err(IdentityVerifyError::Untrusted(format!(
            "identity signature source_id '{}' does not match expected '{expected_source_id}'",
            signed.source_id
        )));
    }
    if !is_valid_sign_purpose(&signed.purpose) || signed.purpose != expected_purpose {
        return Err(IdentityVerifyError::Untrusted(format!(
            "identity signature purpose '{}' does not match expected '{expected_purpose}'",
            signed.purpose
        )));
    }
    let claimed_hash =
        decode_fixed_b64::<32>(&signed.payload_sha256, "identity_signature.payload_sha256")?;
    let expected_hash = sha256_bytes(expected_payload);
    if claimed_hash != expected_hash {
        return Err(IdentityVerifyError::Untrusted(
            "identity signature payload_sha256 digest mismatch".to_owned(),
        ));
    }
    let canonical = canonical_source_sign_bytes(
        &signed.machine_id,
        signed.key_seq,
        &signed.source_id,
        &signed.purpose,
        &expected_hash,
        signed.signed_at,
    );
    verify_ed25519_strict(
        &verified.active_signing_key,
        &canonical,
        &signed.signature,
        "identity_signature",
    )
}

/// Verifies a full [`IdentitySnapshot`] including log integrity, optional pinned `expected_machine_id`,
/// signed profile authenticity, and optional live `expected_nonce` challenge signature.
pub fn verify_identity_snapshot(
    snapshot: &IdentitySnapshot,
    expected_machine_id: Option<&MachineId>,
    expected_nonce: Option<&str>,
) -> Result<VerifiedIdentity, IdentityVerifyError> {
    if snapshot.machine_id != snapshot.log.machine_id {
        return Err(IdentityVerifyError::Untrusted(
            "snapshot machine_id does not match identity log".to_owned(),
        ));
    }
    if let Some(expected) = expected_machine_id
        && &snapshot.machine_id != expected
    {
        return Err(IdentityVerifyError::Untrusted(format!(
            "identity mismatch: expected '{expected}', got '{}'",
            snapshot.machine_id
        )));
    }
    let verified = verify_identity_log(&snapshot.log)?;
    verify_signed_profile(&verified, &snapshot.profile)?;
    if let Some(nonce) = expected_nonce {
        let Some(proof) = snapshot.proof.as_ref() else {
            return Err(IdentityVerifyError::Untrusted(
                "missing live challenge proof in identity snapshot".to_owned(),
            ));
        };
        verify_challenge_proof(&verified, nonce, proof)?;
    }
    Ok(verified)
}

/// Computes the canonical hash of a verified [`KeyEvent`] (used for chaining subsequent rotations).
pub fn canonical_event_hash(event: &KeyEvent) -> Result<[u8; 32], IdentityVerifyError> {
    let canonical = match &event.kind {
        KeyEventKind::Inception {
            signing_key,
            next_key_hash,
        } => {
            let pub_bytes = decode_fixed_b64::<32>(signing_key, "inception.signing_key")?;
            let next_hash = decode_fixed_b64::<32>(next_key_hash, "inception.next_key_hash")?;
            canonical_inception_bytes(&pub_bytes, &next_hash, event.created_at)
        }
        KeyEventKind::Rotate {
            prev_hash,
            revealed_recovery_key,
            signing_key,
            next_key_hash,
        } => {
            let prev = decode_fixed_b64::<32>(prev_hash, "rotate.prev_hash")?;
            let rev =
                decode_fixed_b64::<32>(revealed_recovery_key, "rotate.revealed_recovery_key")?;
            let pub_bytes = decode_fixed_b64::<32>(signing_key, "rotate.signing_key")?;
            let next_hash = decode_fixed_b64::<32>(next_key_hash, "rotate.next_key_hash")?;
            canonical_rotate_bytes(
                event.seq,
                &prev,
                &rev,
                &pub_bytes,
                &next_hash,
                event.created_at,
            )
        }
    };
    let sig_bytes = decode_fixed_b64::<64>(&event.signature, "event.signature")?;
    Ok(hash_event_with_sig(&canonical, &sig_bytes))
}

/// Builds the domain-separated canonical signing bytes for an inception [`KeyEvent`].
#[must_use]
pub fn canonical_inception_bytes(
    signing_key: &[u8; 32],
    next_key_hash: &[u8; 32],
    created_at: i64,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(DOMAIN_INCEPTION.len() + 32 + 32 + 8);
    buf.extend_from_slice(DOMAIN_INCEPTION);
    buf.extend_from_slice(signing_key);
    buf.extend_from_slice(next_key_hash);
    buf.extend_from_slice(&created_at.to_be_bytes());
    buf
}

/// Builds the domain-separated canonical signing bytes for a rotation [`KeyEvent`].
#[must_use]
pub fn canonical_rotate_bytes(
    seq: u64,
    prev_hash: &[u8; 32],
    revealed_recovery_key: &[u8; 32],
    signing_key: &[u8; 32],
    next_key_hash: &[u8; 32],
    created_at: i64,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(DOMAIN_ROTATE.len() + 8 + 32 * 4 + 8);
    buf.extend_from_slice(DOMAIN_ROTATE);
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(prev_hash);
    buf.extend_from_slice(revealed_recovery_key);
    buf.extend_from_slice(signing_key);
    buf.extend_from_slice(next_key_hash);
    buf.extend_from_slice(&created_at.to_be_bytes());
    buf
}

/// Builds the domain-separated canonical signing bytes for an [`IdentityProfile`].
#[must_use]
pub fn canonical_profile_bytes(profile: &IdentityProfile) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(DOMAIN_PROFILE);
    push_len_str(&mut buf, profile.machine_id.as_str());
    buf.extend_from_slice(&profile.version.to_be_bytes());
    push_opt_str(&mut buf, profile.display_name.as_deref());
    push_opt_str(&mut buf, profile.handle.as_deref());
    let ep_count = u32::try_from(profile.endpoints.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&ep_count.to_be_bytes());
    for ep in &profile.endpoints {
        push_len_str(&mut buf, ep);
    }
    buf.extend_from_slice(&profile.updated_at.to_be_bytes());
    buf
}

/// Builds the domain-separated canonical signing bytes for an [`IdentityChallengeProof`].
#[must_use]
pub fn canonical_challenge_bytes(machine_id: &MachineId, nonce: &str, signed_at: i64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(DOMAIN_CHALLENGE.len() + machine_id.len() + nonce.len() + 16);
    buf.extend_from_slice(DOMAIN_CHALLENGE);
    push_len_str(&mut buf, machine_id.as_str());
    push_len_str(&mut buf, nonce);
    buf.extend_from_slice(&signed_at.to_be_bytes());
    buf
}

/// Builds the domain-separated canonical signing bytes for an [`IdentitySignature`].
#[must_use]
pub fn canonical_source_sign_bytes(
    machine_id: &MachineId,
    key_seq: u64,
    source_id: &SourceId,
    purpose: &str,
    payload_sha256: &[u8; 32],
    signed_at: i64,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(
        DOMAIN_SOURCE_SIGN.len() + machine_id.len() + source_id.len() + purpose.len() + 64,
    );
    buf.extend_from_slice(DOMAIN_SOURCE_SIGN);
    push_len_str(&mut buf, machine_id.as_str());
    buf.extend_from_slice(&key_seq.to_be_bytes());
    push_len_str(&mut buf, source_id.as_str());
    push_len_str(&mut buf, purpose);
    buf.extend_from_slice(payload_sha256);
    buf.extend_from_slice(&signed_at.to_be_bytes());
    buf
}

/// Computes SHA-256 over `bytes`.
#[inline]
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn verify_inception_event(
    claimed_id: &MachineId,
    event: &KeyEvent,
) -> Result<VerifiedEventKeys, IdentityVerifyError> {
    if event.seq != 0 {
        return Err(IdentityVerifyError::InvalidFormat(format!(
            "inception event must have seq == 0 (got {})",
            event.seq
        )));
    }
    let KeyEventKind::Inception {
        signing_key,
        next_key_hash,
    } = &event.kind
    else {
        return Err(IdentityVerifyError::InvalidFormat(
            "first identity log event must be 'inception'".to_owned(),
        ));
    };

    let pub_bytes = decode_fixed_b64::<32>(signing_key, "inception.signing_key")?;
    let next_hash = decode_fixed_b64::<32>(next_key_hash, "inception.next_key_hash")?;
    let canonical = canonical_inception_bytes(&pub_bytes, &next_hash, event.created_at);
    let derived_id = MachineId::from_sha256_bytes(&sha256_bytes(&canonical));
    if &derived_id != claimed_id {
        return Err(IdentityVerifyError::Untrusted(format!(
            "machine_id '{claimed_id}' does not match inception digest '{derived_id}'"
        )));
    }

    verify_ed25519_strict(&pub_bytes, &canonical, &event.signature, "inception")?;
    let sig_bytes = decode_fixed_b64::<64>(&event.signature, "inception.signature")?;
    let event_hash = hash_event_with_sig(&canonical, &sig_bytes);
    Ok(VerifiedEventKeys {
        signing_key: pub_bytes,
        next_key_hash: next_hash,
        event_hash,
    })
}

fn verify_rotate_event(
    event: &KeyEvent,
    expected_seq: u64,
    expected_prev_hash: &[u8; 32],
    expected_next_hash: &[u8; 32],
) -> Result<VerifiedEventKeys, IdentityVerifyError> {
    if event.seq != expected_seq {
        return Err(IdentityVerifyError::InvalidFormat(format!(
            "rotate event sequence gap: expected {expected_seq}, got {}",
            event.seq
        )));
    }
    let KeyEventKind::Rotate {
        prev_hash,
        revealed_recovery_key,
        signing_key,
        next_key_hash,
    } = &event.kind
    else {
        return Err(IdentityVerifyError::InvalidFormat(
            "non-genesis identity log event must be 'rotate'".to_owned(),
        ));
    };

    let prev = decode_fixed_b64::<32>(prev_hash, "rotate.prev_hash")?;
    if &prev != expected_prev_hash {
        return Err(IdentityVerifyError::Untrusted(
            "rotate event prev_hash does not match prior event".to_owned(),
        ));
    }
    let revealed_pub =
        decode_fixed_b64::<32>(revealed_recovery_key, "rotate.revealed_recovery_key")?;
    if &sha256_bytes(&revealed_pub) != expected_next_hash {
        return Err(IdentityVerifyError::Untrusted(
            "rotate revealed_recovery_key does not match prior next_key_hash commitment".to_owned(),
        ));
    }
    let new_pub = decode_fixed_b64::<32>(signing_key, "rotate.signing_key")?;
    let new_next = decode_fixed_b64::<32>(next_key_hash, "rotate.next_key_hash")?;

    let canonical = canonical_rotate_bytes(
        event.seq,
        &prev,
        &revealed_pub,
        &new_pub,
        &new_next,
        event.created_at,
    );
    verify_ed25519_strict(&revealed_pub, &canonical, &event.signature, "rotate")?;
    let sig_bytes = decode_fixed_b64::<64>(&event.signature, "rotate.signature")?;
    let event_hash = hash_event_with_sig(&canonical, &sig_bytes);
    Ok(VerifiedEventKeys {
        signing_key: new_pub,
        next_key_hash: new_next,
        event_hash,
    })
}

fn hash_event_with_sig(canonical_body: &[u8], sig: &[u8; 64]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_EVENT_HASH);
    hasher.update(canonical_body);
    hasher.update(sig);
    hasher.finalize().into()
}

fn push_len_str(buf: &mut Vec<u8>, s: &str) {
    let len = u32::try_from(s.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn push_opt_str(buf: &mut Vec<u8>, opt: Option<&str>) {
    match opt {
        None => buf.push(0),
        Some(val) => {
            buf.push(1);
            push_len_str(buf, val);
        }
    }
}

fn verify_ed25519_strict(
    public_key: &[u8; 32],
    payload: &[u8],
    sig_b64: &str,
    context: &str,
) -> Result<(), IdentityVerifyError> {
    let vk = VerifyingKey::from_bytes(public_key).map_err(|err| {
        IdentityVerifyError::Untrusted(format!("invalid Ed25519 public key in {context}: {err}"))
    })?;
    let sig_bytes = decode_fixed_b64::<64>(sig_b64, context)?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(payload, &sig).map_err(|err| {
        IdentityVerifyError::Untrusted(format!("invalid Ed25519 signature in {context}: {err}"))
    })
}

fn decode_fixed_b64<const N: usize>(
    raw: &str,
    field: &str,
) -> Result<[u8; N], IdentityVerifyError> {
    let decoded = URL_SAFE_NO_PAD.decode(raw.trim()).map_err(|err| {
        IdentityVerifyError::InvalidFormat(format!("invalid base64url '{field}': {err}"))
    })?;
    decoded.try_into().map_err(|vec: Vec<u8>| {
        IdentityVerifyError::InvalidFormat(format!(
            "invalid byte length for '{field}': expected {N}, got {}",
            vec.len()
        ))
    })
}
