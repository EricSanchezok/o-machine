// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cryptographic self-certifying identity (KERI-inspired Ed25519 pre-rotation), signed mutable
//! profiles, live challenge proofs, and zeroized secret key wrappers.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, Signer as _, SigningKey};
pub use proto::identity::verify::VerifiedIdentity;
use proto::identity::verify::{
    IdentityVerifyError, canonical_challenge_bytes, canonical_event_hash,
    canonical_inception_bytes, canonical_profile_bytes, canonical_rotate_bytes,
    canonical_source_sign_bytes, sha256_bytes,
};
use proto::identity::{
    IdentityChallengeProof, IdentityLog, IdentityProfile, IdentitySignature, IdentitySnapshot,
    KeyEvent, KeyEventKind, SignedIdentityProfile,
};
use proto::{MachineId, SourceId};
use rand::Rng as _;
use zeroize::Zeroize;

use crate::error::{KernelError, Result};

/// Human-readable prefix for exported offline cold recovery keys (`"om-rec-<base64url>"`).
pub const RECOVERY_KEY_PREFIX: &str = "om-rec-";

fn map_verify_err(err: IdentityVerifyError) -> KernelError {
    match err {
        IdentityVerifyError::InvalidFormat(msg) => KernelError::InvalidArgument(msg),
        IdentityVerifyError::Untrusted(msg) => KernelError::Unauthorized(msg),
    }
}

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

    pub(crate) fn sign_bytes(&self, payload: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.0).sign(payload).to_bytes()
    }

    pub(crate) fn verify_bytes(&self, payload: &[u8], signature: &[u8; 64]) -> bool {
        let sig = Signature::from_bytes(signature);
        SigningKey::from_bytes(&self.0)
            .verifying_key()
            .verify_strict(payload, &sig)
            .is_ok()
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
        let decoded = URL_SAFE_NO_PAD.decode(body).map_err(|err| {
            KernelError::InvalidArgument(format!("invalid base64url recovery_key: {err}"))
        })?;
        let bytes: [u8; 32] = decoded.try_into().map_err(|v: Vec<u8>| {
            KernelError::InvalidArgument(format!(
                "invalid recovery_key length: expected 32 bytes, got {}",
                v.len()
            ))
        })?;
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
    let prev_hash = canonical_event_hash(last_event).map_err(map_verify_err)?;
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

/// Produces a domain-separated HSM Ed25519 signature over `payload` bound to `source_id`, `purpose`,
/// and active `key_seq` under the machine's active Ed25519 hot signing key.
#[must_use]
pub fn sign_source_payload(
    signing_key: &SigningKeySecret,
    machine_id: MachineId,
    key_seq: u64,
    source_id: SourceId,
    purpose: impl Into<String>,
    payload: &[u8],
    now_ms: i64,
) -> IdentitySignature {
    let purpose = purpose.into();
    let payload_hash = sha256_bytes(payload);
    let canonical = canonical_source_sign_bytes(
        &machine_id,
        key_seq,
        &source_id,
        &purpose,
        &payload_hash,
        now_ms,
    );
    let sig = signing_key.sign_bytes(&canonical);
    IdentitySignature {
        machine_id,
        key_seq,
        source_id,
        purpose,
        payload_sha256: URL_SAFE_NO_PAD.encode(payload_hash),
        signed_at: now_ms,
        signature: URL_SAFE_NO_PAD.encode(sig),
    }
}

/// Offline-verifies a domain-separated [`IdentitySignature`] against `verified`, `expected_source_id`,
/// `expected_purpose`, and `expected_payload`.
pub fn verify_identity_signature(
    verified: &VerifiedIdentity,
    signed: &IdentitySignature,
    expected_source_id: &SourceId,
    expected_purpose: &str,
    expected_payload: &[u8],
) -> Result<()> {
    proto::identity::verify::verify_identity_signature(
        verified,
        signed,
        expected_source_id,
        expected_purpose,
        expected_payload,
    )
    .map_err(map_verify_err)
}

/// Offline-verifies an entire hash-chained [`IdentityLog`] from `seq == 0` through the latest event.
pub fn verify_identity_log(log: &IdentityLog) -> Result<VerifiedIdentity> {
    proto::identity::verify::verify_identity_log(log).map_err(map_verify_err)
}

/// Offline-verifies that `signed_profile` belongs to `verified.machine_id` and carries a valid
/// strict Ed25519 signature under `verified.active_signing_key`.
pub fn verify_signed_profile(
    verified: &VerifiedIdentity,
    signed_profile: &SignedIdentityProfile,
) -> Result<()> {
    proto::identity::verify::verify_signed_profile(verified, signed_profile).map_err(map_verify_err)
}

/// Offline-verifies a live [`IdentityChallengeProof`] against `verified` and `expected_nonce`.
pub fn verify_challenge_proof(
    verified: &VerifiedIdentity,
    expected_nonce: &str,
    proof: &IdentityChallengeProof,
) -> Result<()> {
    proto::identity::verify::verify_challenge_proof(verified, expected_nonce, proof)
        .map_err(map_verify_err)
}

/// Verifies a full [`IdentitySnapshot`] including log integrity, optional pinned `expected_machine_id`,
/// signed profile authenticity, and optional live `expected_nonce` challenge signature.
pub fn verify_identity_snapshot(
    snapshot: &IdentitySnapshot,
    expected_machine_id: Option<&MachineId>,
    expected_nonce: Option<&str>,
) -> Result<VerifiedIdentity> {
    proto::identity::verify::verify_identity_snapshot(snapshot, expected_machine_id, expected_nonce)
        .map_err(map_verify_err)
}
