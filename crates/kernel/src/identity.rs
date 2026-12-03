// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cryptographic self-certifying identity (KERI-inspired Ed25519 pre-rotation), signed mutable
//! profiles, live challenge proofs, and zeroized secret key wrappers.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use proto::MachineId;
use proto::identity::{
    IdentityChallengeProof, IdentityLog, IdentityProfile, IdentitySnapshot, KeyEvent, KeyEventKind,
    SignedIdentityProfile,
};
use rand::Rng as _;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroize;

use crate::error::{KernelError, Result};

/// Human-readable prefix for exported offline cold recovery keys (`"om-rec-<base64url>"`).
pub const RECOVERY_KEY_PREFIX: &str = "om-rec-";

const DOMAIN_INCEPTION: &[u8] = b"omachine.id.inception.v1\0";
const DOMAIN_ROTATE: &[u8] = b"omachine.id.rotate.v1\0";
const DOMAIN_EVENT_HASH: &[u8] = b"omachine.id.event_hash.v1\0";
const DOMAIN_PROFILE: &[u8] = b"omachine.id.profile.v1\0";
const DOMAIN_CHALLENGE: &[u8] = b"omachine.id.challenge.v1\0";

/// Zeroized-on-drop Ed25519 online signing private key (32-byte seed).
///
/// Kept strictly in memory or in a `0600` host keystore file; never serialized into `StateStore`.
#[derive(Clone)]
pub struct SigningKeySecret([u8; 32]);

impl SigningKeySecret {
    /// Generates a cryptographically secure random Ed25519 signing seed.
    #[must_use]
    pub fn generate() -> Self {
        let mut seed = [0_u8; 32];
        rand::rng().fill_bytes(&mut seed);
        Self(seed)
    }

    /// Constructs a [`SigningKeySecret`] from raw 32-byte Ed25519 seed bytes.
    #[must_use]
    pub const fn from_bytes(seed: [u8; 32]) -> Self {
        Self(seed)
    }

    /// Exposes the raw 32-byte seed strictly for host keystore persistence (`0600` file).
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Derives the 32-byte Ed25519 public verifying key bytes.
    #[must_use]
    pub fn public_key_bytes(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.0).verifying_key().to_bytes()
    }

    /// Encodes the corresponding Ed25519 public key as unpadded `Base64URL`.
    #[must_use]
    pub fn public_key_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public_key_bytes())
    }

    fn sign_bytes(&self, payload: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.0).sign(payload).to_bytes()
    }
}

impl Drop for SigningKeySecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SigningKeySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKeySecret")
            .field("public_key", &self.public_key_b64())
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Zeroized-on-drop offline cold Ed25519 recovery private key used exclusively to pre-commit
/// and authorize key rotations (`KeyEventKind::Rotate`) without changing [`MachineId`].
#[derive(Clone)]
pub struct RecoveryKey([u8; 32]);

impl RecoveryKey {
    /// Generates a cryptographically secure random offline recovery key.
    #[must_use]
    pub fn generate() -> Self {
        let mut seed = [0_u8; 32];
        rand::rng().fill_bytes(&mut seed);
        Self(seed)
    }

    /// Constructs a [`RecoveryKey`] from raw 32-byte Ed25519 seed bytes.
    #[must_use]
    pub const fn from_bytes(seed: [u8; 32]) -> Self {
        Self(seed)
    }

    /// Derives the 32-byte Ed25519 recovery public key bytes.
    #[must_use]
    pub fn public_key_bytes(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.0).verifying_key().to_bytes()
    }

    /// Computes the SHA-256 pre-rotation commitment digest of this recovery public key.
    #[must_use]
    pub fn public_key_sha256(&self) -> [u8; 32] {
        sha256_bytes(&self.public_key_bytes())
    }

    /// Formats this cold key into the canonical `"om-rec-<base64url>"` offline backup string.
    #[must_use]
    pub fn to_recovery_string(&self) -> String {
        format!("{RECOVERY_KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(self.0))
    }

    /// Parses an offline `"om-rec-<base64url>"` recovery key string.
    pub fn from_recovery_string(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let Some(body) = trimmed.strip_prefix(RECOVERY_KEY_PREFIX) else {
            return Err(KernelError::InvalidArgument(format!(
                "recovery key must start with '{RECOVERY_KEY_PREFIX}'"
            )));
        };
        let bytes = decode_fixed_b64::<32>(body, "recovery_key")?;
        Ok(Self(bytes))
    }

    fn sign_bytes(&self, payload: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.0).sign(payload).to_bytes()
    }
}

impl Drop for RecoveryKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryKey")
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Complete material produced when initializing a new O-Machine identity.
#[derive(Debug)]
pub struct GeneratedIdentity {
    /// Verifiable genesis [`IdentityLog`] (`seq == 0`).
    pub log: IdentityLog,
    /// Version-1 [`SignedIdentityProfile`] authenticated by `signing_key`.
    pub profile: SignedIdentityProfile,
    /// Online Ed25519 hot signing private key (persist strictly in `0600` host keystore).
    pub signing_key: SigningKeySecret,
    /// One-time offline cold recovery private key (display once to user; never store on server disk).
    pub recovery_key: RecoveryKey,
}

/// Complete material produced by an offline or administrative [`rotate_identity`] transition.
#[derive(Debug)]
pub struct RotatedIdentity {
    /// Updated [`IdentityLog`] with the appended `Rotate` event.
    pub log: IdentityLog,
    /// Newly appended `KeyEvent` (`seq = prev.seq + 1`).
    pub event: KeyEvent,
    /// Replacement online Ed25519 hot signing private key.
    pub signing_key: SigningKeySecret,
    /// Fresh pre-committed offline recovery private key for the *next* future rotation.
    pub recovery_key: RecoveryKey,
}

/// Cryptographically verified active state derived purely offline from an [`IdentityLog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// Immutable self-certifying machine identifier.
    pub machine_id: MachineId,
    /// Current authoritative Ed25519 online signing public key bytes.
    pub active_signing_key: [u8; 32],
    /// Sequence number of the latest verified key event.
    pub active_seq: u64,
    /// SHA-256 commitment digest of the pre-rotated next recovery public key.
    pub next_key_hash: [u8; 32],
}

/// Generates a high-entropy random secret string prefixed with `prefix` (`byte_len` CSPRNG bytes).
#[must_use]
pub fn generate_random_secret(prefix: &str, byte_len: usize) -> String {
    let mut raw = vec![0_u8; byte_len];
    rand::rng().fill_bytes(&mut raw);
    let encoded = URL_SAFE_NO_PAD.encode(&raw);
    raw.zeroize();
    format!("{prefix}{encoded}")
}

/// Generates a fresh KERI-style self-certifying identity (`seq == 0` `Inception`), initial signed
/// profile (`version == 1`), hot signing key, and offline pre-committed recovery key.
#[must_use]
pub fn generate_identity(
    now_ms: i64,
    display_name: Option<String>,
    handle: Option<String>,
    endpoints: Vec<String>,
) -> GeneratedIdentity {
    let signing_key = SigningKeySecret::generate();
    let recovery_key = RecoveryKey::generate();

    let pub_bytes = signing_key.public_key_bytes();
    let next_hash = recovery_key.public_key_sha256();
    let canonical = canonical_inception_bytes(&pub_bytes, &next_hash, now_ms);
    let machine_id = MachineId::from_sha256_bytes(&sha256_bytes(&canonical));
    let sig_bytes = signing_key.sign_bytes(&canonical);

    let event = KeyEvent {
        seq: 0,
        created_at: now_ms,
        kind: KeyEventKind::Inception {
            signing_key: URL_SAFE_NO_PAD.encode(pub_bytes),
            next_key_hash: URL_SAFE_NO_PAD.encode(next_hash),
        },
        signature: URL_SAFE_NO_PAD.encode(sig_bytes),
    };
    let log = IdentityLog {
        machine_id: machine_id.clone(),
        events: vec![event],
    };
    let profile = sign_profile(
        &signing_key,
        IdentityProfile {
            machine_id,
            version: 1,
            display_name,
            handle,
            endpoints,
            updated_at: now_ms,
        },
    );

    GeneratedIdentity {
        log,
        profile,
        signing_key,
        recovery_key,
    }
}

/// Rotates an existing [`IdentityLog`] using its pre-committed offline [`RecoveryKey`], issuing
/// a replacement hot signing key and fresh next recovery key while keeping [`MachineId`] unchanged.
pub fn rotate_identity(
    current_log: &IdentityLog,
    recovery_key: &RecoveryKey,
    now_ms: i64,
) -> Result<RotatedIdentity> {
    let verified = verify_identity_log(current_log)?;
    let revealed_pub = recovery_key.public_key_bytes();
    if sha256_bytes(&revealed_pub) != verified.next_key_hash {
        return Err(KernelError::Unauthorized(
            "recovery key does not match the pre-committed next_key_hash".to_owned(),
        ));
    }

    let Some(last_event) = current_log.events.last() else {
        return Err(KernelError::InvalidArgument(
            "identity log must not be empty".to_owned(),
        ));
    };
    let prev_hash = canonical_event_hash(last_event)?;
    let next_seq = verified.active_seq.saturating_add(1);

    let new_signing = SigningKeySecret::generate();
    let new_recovery = RecoveryKey::generate();
    let new_pub = new_signing.public_key_bytes();
    let new_next_hash = new_recovery.public_key_sha256();

    let canonical = canonical_rotate_bytes(
        next_seq,
        &prev_hash,
        &revealed_pub,
        &new_pub,
        &new_next_hash,
        now_ms,
    );
    let sig_bytes = recovery_key.sign_bytes(&canonical);

    let event = KeyEvent {
        seq: next_seq,
        created_at: now_ms,
        kind: KeyEventKind::Rotate {
            prev_hash: URL_SAFE_NO_PAD.encode(prev_hash),
            revealed_recovery_key: URL_SAFE_NO_PAD.encode(revealed_pub),
            signing_key: URL_SAFE_NO_PAD.encode(new_pub),
            next_key_hash: URL_SAFE_NO_PAD.encode(new_next_hash),
        },
        signature: URL_SAFE_NO_PAD.encode(sig_bytes),
    };

    let mut updated_log = current_log.clone();
    updated_log.events.push(event.clone());

    Ok(RotatedIdentity {
        log: updated_log,
        event,
        signing_key: new_signing,
        recovery_key: new_recovery,
    })
}

/// Authenticates a mutable [`IdentityProfile`] using the active Ed25519 hot signing key.
#[must_use]
pub fn sign_profile(
    signing_key: &SigningKeySecret,
    profile: IdentityProfile,
) -> SignedIdentityProfile {
    let payload = canonical_profile_bytes(&profile);
    let sig = signing_key.sign_bytes(&payload);
    SignedIdentityProfile {
        profile,
        signature: URL_SAFE_NO_PAD.encode(sig),
    }
}

/// Produces a live liveness proof binding caller-chosen `nonce` to the active Ed25519 hot key.
#[must_use]
pub fn sign_challenge(
    signing_key: &SigningKeySecret,
    machine_id: MachineId,
    nonce: impl Into<String>,
    now_ms: i64,
) -> IdentityChallengeProof {
    let nonce = nonce.into();
    let payload = canonical_challenge_bytes(&machine_id, &nonce, now_ms);
    let sig = signing_key.sign_bytes(&payload);
    IdentityChallengeProof {
        machine_id,
        nonce,
        signed_at: now_ms,
        signature: URL_SAFE_NO_PAD.encode(sig),
    }
}

/// Offline-verifies an entire hash-chained [`IdentityLog`] from `seq == 0` through the latest event.
pub fn verify_identity_log(log: &IdentityLog) -> Result<VerifiedIdentity> {
    let Some((first, rest)) = log.events.split_first() else {
        return Err(KernelError::InvalidArgument(
            "identity log must contain at least an inception event".to_owned(),
        ));
    };

    let (mut active_pub, mut next_hash, mut prev_hash) =
        verify_inception_event(&log.machine_id, first)?;
    let mut expected_seq: u64 = 1;

    for event in rest {
        let (new_pub, new_next_hash, event_hash) =
            verify_rotate_event(event, expected_seq, &prev_hash, &next_hash)?;
        active_pub = new_pub;
        next_hash = new_next_hash;
        prev_hash = event_hash;
        expected_seq = expected_seq.saturating_add(1);
    }

    Ok(VerifiedIdentity {
        machine_id: log.machine_id.clone(),
        active_signing_key: active_pub,
        active_seq: expected_seq - 1,
        next_key_hash: next_hash,
    })
}

/// Offline-verifies that `signed_profile` belongs to `verified.machine_id` and carries a valid
/// strict Ed25519 signature under `verified.active_signing_key`.
pub fn verify_signed_profile(
    verified: &VerifiedIdentity,
    signed_profile: &SignedIdentityProfile,
) -> Result<()> {
    if signed_profile.profile.machine_id != verified.machine_id {
        return Err(KernelError::Unauthorized(format!(
            "profile machine_id '{}' does not match verified '{}'",
            signed_profile.profile.machine_id, verified.machine_id
        )));
    }
    if signed_profile.profile.version == 0 {
        return Err(KernelError::InvalidArgument(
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
) -> Result<()> {
    if proof.machine_id != verified.machine_id {
        return Err(KernelError::Unauthorized(format!(
            "challenge proof machine_id '{}' does not match verified '{}'",
            proof.machine_id, verified.machine_id
        )));
    }
    if proof.nonce != expected_nonce {
        return Err(KernelError::Unauthorized(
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

/// Verifies a full [`IdentitySnapshot`] including log integrity, optional pinned `expected_machine_id`,
/// signed profile authenticity, and optional live `expected_nonce` challenge signature.
pub fn verify_identity_snapshot(
    snapshot: &IdentitySnapshot,
    expected_machine_id: Option<&MachineId>,
    expected_nonce: Option<&str>,
) -> Result<VerifiedIdentity> {
    if snapshot.machine_id != snapshot.log.machine_id {
        return Err(KernelError::Unauthorized(
            "snapshot machine_id does not match identity log".to_owned(),
        ));
    }
    if let Some(expected) = expected_machine_id
        && &snapshot.machine_id != expected
    {
        return Err(KernelError::Unauthorized(format!(
            "identity mismatch: expected '{expected}', got '{}'",
            snapshot.machine_id
        )));
    }
    let verified = verify_identity_log(&snapshot.log)?;
    verify_signed_profile(&verified, &snapshot.profile)?;
    if let Some(nonce) = expected_nonce {
        let Some(proof) = snapshot.proof.as_ref() else {
            return Err(KernelError::Unauthorized(
                "missing live challenge proof in identity snapshot".to_owned(),
            ));
        };
        verify_challenge_proof(&verified, nonce, proof)?;
    }
    Ok(verified)
}

fn verify_inception_event(
    claimed_id: &MachineId,
    event: &KeyEvent,
) -> Result<([u8; 32], [u8; 32], [u8; 32])> {
    if event.seq != 0 {
        return Err(KernelError::InvalidArgument(format!(
            "inception event must have seq == 0 (got {})",
            event.seq
        )));
    }
    let KeyEventKind::Inception {
        signing_key,
        next_key_hash,
    } = &event.kind
    else {
        return Err(KernelError::InvalidArgument(
            "first identity log event must be 'inception'".to_owned(),
        ));
    };

    let pub_bytes = decode_fixed_b64::<32>(signing_key, "inception.signing_key")?;
    let next_hash = decode_fixed_b64::<32>(next_key_hash, "inception.next_key_hash")?;
    let canonical = canonical_inception_bytes(&pub_bytes, &next_hash, event.created_at);
    let derived_id = MachineId::from_sha256_bytes(&sha256_bytes(&canonical));
    if &derived_id != claimed_id {
        return Err(KernelError::Unauthorized(format!(
            "machine_id '{claimed_id}' does not match inception digest '{derived_id}'"
        )));
    }

    verify_ed25519_strict(&pub_bytes, &canonical, &event.signature, "inception")?;
    let sig_bytes = decode_fixed_b64::<64>(&event.signature, "inception.signature")?;
    let event_hash = hash_event_with_sig(&canonical, &sig_bytes);
    Ok((pub_bytes, next_hash, event_hash))
}

fn verify_rotate_event(
    event: &KeyEvent,
    expected_seq: u64,
    expected_prev_hash: &[u8; 32],
    expected_next_hash: &[u8; 32],
) -> Result<([u8; 32], [u8; 32], [u8; 32])> {
    if event.seq != expected_seq {
        return Err(KernelError::InvalidArgument(format!(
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
        return Err(KernelError::InvalidArgument(
            "non-genesis identity log event must be 'rotate'".to_owned(),
        ));
    };

    let prev = decode_fixed_b64::<32>(prev_hash, "rotate.prev_hash")?;
    if &prev != expected_prev_hash {
        return Err(KernelError::Unauthorized(
            "rotate event prev_hash does not match prior event".to_owned(),
        ));
    }
    let revealed_pub =
        decode_fixed_b64::<32>(revealed_recovery_key, "rotate.revealed_recovery_key")?;
    if &sha256_bytes(&revealed_pub) != expected_next_hash {
        return Err(KernelError::Unauthorized(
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
    Ok((new_pub, new_next, event_hash))
}

fn canonical_event_hash(event: &KeyEvent) -> Result<[u8; 32]> {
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

fn hash_event_with_sig(canonical_body: &[u8], sig: &[u8; 64]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_EVENT_HASH);
    hasher.update(canonical_body);
    hasher.update(sig);
    hasher.finalize().into()
}

fn canonical_inception_bytes(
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

fn canonical_rotate_bytes(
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

fn canonical_profile_bytes(profile: &IdentityProfile) -> Vec<u8> {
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

fn canonical_challenge_bytes(machine_id: &MachineId, nonce: &str, signed_at: i64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(DOMAIN_CHALLENGE.len() + machine_id.len() + nonce.len() + 16);
    buf.extend_from_slice(DOMAIN_CHALLENGE);
    push_len_str(&mut buf, machine_id.as_str());
    push_len_str(&mut buf, nonce);
    buf.extend_from_slice(&signed_at.to_be_bytes());
    buf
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
) -> Result<()> {
    let vk = VerifyingKey::from_bytes(public_key).map_err(|err| {
        KernelError::Unauthorized(format!("invalid Ed25519 public key in {context}: {err}"))
    })?;
    let sig_bytes = decode_fixed_b64::<64>(sig_b64, context)?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(payload, &sig).map_err(|err| {
        KernelError::Unauthorized(format!("invalid Ed25519 signature in {context}: {err}"))
    })
}

fn decode_fixed_b64<const N: usize>(raw: &str, field: &str) -> Result<[u8; N]> {
    let decoded = URL_SAFE_NO_PAD.decode(raw.trim()).map_err(|err| {
        KernelError::InvalidArgument(format!("invalid base64url '{field}': {err}"))
    })?;
    decoded.try_into().map_err(|vec: Vec<u8>| {
        KernelError::InvalidArgument(format!(
            "invalid byte length for '{field}': expected {N}, got {}",
            vec.len()
        ))
    })
}

#[inline]
fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
