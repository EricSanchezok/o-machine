// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cryptographic KERI-inspired machine identity authority mounted on [`Gateway`]:
//! installation, real-time challenge proofs, signed profile patches, and key rotation.

use std::sync::Arc;

use async_trait::async_trait;
use proto::identity::{
    FieldPatch, IdentityLog, IdentityProfilePatch, IdentitySignRequest, IdentitySignature,
    IdentitySnapshot, SignedIdentityProfile,
};
use proto::{MachineId, SourceId};

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::identity::{
    SigningKeySecret, generate_identity, sign_challenge, sign_profile, sign_source_payload,
    verify_identity_log, verify_signed_profile,
};

pub(super) const IDENTITY_LOG_STATE_KEY: &str = "kernel:identity:log";
pub(super) const IDENTITY_PROFILE_STATE_KEY: &str = "kernel:identity:profile";

/// Host durability hook persisting signed KERI identity updates immediately to the cryptographic
/// keystore (`identity/identity_profile.json`, `identity/identity_log.json`, `identity/signing.key`)
/// before publishing them into live memory.
#[async_trait]
pub trait IdentitySink: Send + Sync {
    /// Merges the host's current listener addresses into an operator-supplied or existing
    /// endpoint list. Runs under the identity mutation lock and must not block or do I/O.
    fn reconcile_endpoints(
        &self,
        _endpoints: &mut Vec<String>,
        _operator_replacement: bool,
    ) -> Result<()> {
        Ok(())
    }

    /// Atomically persists a re-signed [`SignedIdentityProfile`] to the host keystore.
    async fn persist_profile(&self, profile: &SignedIdentityProfile) -> Result<()>;

    /// Atomically persists a rotated key bundle (`log`, `profile`, `signing_key`) to the host keystore.
    async fn persist_rotation(
        &self,
        log: &IdentityLog,
        profile: &SignedIdentityProfile,
        signing_key: &SigningKeySecret,
    ) -> Result<()>;
}

pub(super) struct LiveIdentity {
    pub(super) log: IdentityLog,
    pub(super) profile: SignedIdentityProfile,
    pub(super) signing_key: SigningKeySecret,
}

impl Gateway {
    /// Installs an [`IdentitySink`] so runtime identity profile updates and key rotations flush
    /// atomically to host disk before taking effect in memory.
    pub fn set_identity_sink(&self, sink: Arc<dyn IdentitySink>) {
        let mut guard = self
            .identity_sink
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(sink);
    }

    fn identity_sink(&self) -> Option<Arc<dyn IdentitySink>> {
        self.identity_sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Validates and installs the machine's cryptographic identity, persisting public `log` and
    /// `profile` into [`crate::store::StateStore`] while keeping `signing_key` strictly in memory.
    pub async fn install_identity(
        &self,
        log: IdentityLog,
        profile: SignedIdentityProfile,
        signing_key: SigningKeySecret,
    ) -> Result<MachineId> {
        let _op_guard = self.identity_op_lock.lock().await;
        let verified = verify_identity_log(&log)?;
        if signing_key.public_key_bytes() != verified.active_signing_key {
            return Err(KernelError::Unauthorized(
                "signing_key does not match the active Ed25519 public key in identity_log"
                    .to_owned(),
            ));
        }
        verify_signed_profile(&verified, &profile)?;
        self.state.set_typed(IDENTITY_LOG_STATE_KEY, &log).await?;
        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &profile)
            .await?;
        let machine_id = verified.machine_id;
        let mut slot = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(LiveIdentity {
            log,
            profile,
            signing_key,
        });
        Ok(machine_id)
    }

    /// Generates and installs an ephemeral in-memory identity (handy for tests and transient runs).
    pub async fn init_ephemeral_identity(
        &self,
        display_name: Option<String>,
        handle: Option<String>,
        endpoints: Vec<String>,
    ) -> Result<MachineId> {
        let generated = generate_identity(self.clock.now_ms(), display_name, handle, endpoints);
        self.install_identity(generated.log, generated.profile, generated.signing_key)
            .await
    }

    /// Returns the installed immutable [`MachineId`], or `None` if no identity has been installed.
    pub fn machine_id(&self) -> Option<MachineId> {
        self.identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|id| id.log.machine_id.clone())
    }

    /// Atomically reads both the installed [`MachineId`] and current signed profile `version`
    /// under a single read lock acquisition.
    pub fn machine_id_and_profile_version(&self) -> Option<(MachineId, u64)> {
        self.identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|id| (id.log.machine_id.clone(), id.profile.profile.version))
    }

    /// Builds a public verifiable [`IdentitySnapshot`], optionally signing `nonce` with the active
    /// Ed25519 hot key to prove real-time private-key possession.
    pub fn identity_snapshot(&self, nonce: Option<&str>) -> Result<IdentitySnapshot> {
        if let Some(raw_nonce) = nonce {
            validate_challenge_nonce(raw_nonce)?;
        }
        let guard = self
            .identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(live) = guard.as_ref() else {
            return Err(KernelError::InvalidArgument(
                "machine identity is not initialized".to_owned(),
            ));
        };
        let proof = nonce.map(|n| {
            sign_challenge(
                &live.signing_key,
                live.log.machine_id.clone(),
                n.trim(),
                self.clock.now_ms(),
            )
        });
        Ok(IdentitySnapshot {
            machine_id: live.log.machine_id.clone(),
            log: live.log.clone(),
            profile: live.profile.clone(),
            proof,
        })
    }

    /// Produces a domain-separated HSM Ed25519 signature over `req` bound to the caller's
    /// server-authoritative `source_id`, keeping the machine's private key strictly inside `Gateway`.
    pub fn sign_source_payload(
        &self,
        source_id: &SourceId,
        req: &IdentitySignRequest,
    ) -> Result<IdentitySignature> {
        let (purpose, payload_bytes) = req
            .decode_validated()
            .map_err(KernelError::InvalidArgument)?;
        let guard = self
            .identity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(live) = guard.as_ref() else {
            return Err(KernelError::InvalidArgument(
                "machine identity is not initialized".to_owned(),
            ));
        };
        let key_seq = live.log.events.last().map_or(0, |e| e.seq);
        Ok(sign_source_payload(
            &live.signing_key,
            live.log.machine_id.clone(),
            key_seq,
            source_id.clone(),
            purpose,
            &payload_bytes,
            self.clock.now_ms(),
        ))
    }

    /// When mutable identity metadata (`display_name`, `handle`, `endpoints`) changes, increments
    /// `version`, re-signs with the active hot key, flushes through any installed [`IdentitySink`],
    /// and persists to [`crate::store::StateStore`] under serialized identity mutation ordering.
    pub async fn update_identity_profile(
        &self,
        patch: IdentityProfilePatch,
    ) -> Result<SignedIdentityProfile> {
        let _op_guard = self.identity_op_lock.lock().await;
        let sink = self.identity_sink();
        let updated = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity is not initialized".to_owned(),
                ));
            };
            let mut next = live.profile.profile.clone();
            apply_string_patch(&mut next.display_name, patch.display_name);
            apply_string_patch(&mut next.handle, patch.handle);
            let operator_replacement = patch.endpoints.is_some();
            if let Some(endpoints) = patch.endpoints {
                next.endpoints = clean_endpoints(endpoints);
            }
            if let Some(sink) = &sink {
                sink.reconcile_endpoints(&mut next.endpoints, operator_replacement)?;
            }
            if next == live.profile.profile {
                return Ok(live.profile.clone());
            }
            next.version = next.version.saturating_add(1);
            next.updated_at = self.clock.now_ms();
            sign_profile(&live.signing_key, next)
        };

        if let Some(sink) = sink {
            sink.persist_profile(&updated).await?;
        }
        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &updated)
            .await?;
        let mut guard = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let machine_id = guard.as_ref().map(|live| live.log.machine_id.clone());
        if let Some(live) = guard.as_mut() {
            live.profile = updated.clone();
        }
        drop(guard);
        tracing::info!(
            machine_id = machine_id.as_deref().unwrap_or("uninitialized"),
            profile_version = updated.profile.version,
            "identity profile updated"
        );
        Ok(updated)
    }

    /// Atomically applies a verified key-rotation [`IdentityLog`] + replacement [`SigningKeySecret`],
    /// re-signing the current profile at `version + 1` while preserving [`MachineId`].
    pub async fn apply_identity_rotation(
        &self,
        new_log: IdentityLog,
        new_signing_key: SigningKeySecret,
    ) -> Result<IdentitySnapshot> {
        let _op_guard = self.identity_op_lock.lock().await;
        let verified = verify_identity_log(&new_log)?;
        if new_signing_key.public_key_bytes() != verified.active_signing_key {
            return Err(KernelError::Unauthorized(
                "new signing_key does not match rotated identity_log".to_owned(),
            ));
        }

        let new_profile = {
            let guard = self
                .identity
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(live) = guard.as_ref() else {
                return Err(KernelError::InvalidArgument(
                    "machine identity is not initialized".to_owned(),
                ));
            };
            if live.log.machine_id != verified.machine_id {
                return Err(KernelError::Unauthorized(
                    "rotated log machine_id does not match current identity".to_owned(),
                ));
            }
            let current_seq = live.log.events.last().map_or(0, |e| e.seq);
            if verified.active_seq <= current_seq {
                return Err(KernelError::InvalidArgument(format!(
                    "rotated log seq ({}) must exceed current seq ({current_seq})",
                    verified.active_seq
                )));
            }
            let mut next = live.profile.profile.clone();
            next.version = next.version.saturating_add(1);
            next.updated_at = self.clock.now_ms();
            sign_profile(&new_signing_key, next)
        };

        if let Some(sink) = self.identity_sink() {
            sink.persist_rotation(&new_log, &new_profile, &new_signing_key)
                .await?;
        }
        self.state
            .set_typed(IDENTITY_LOG_STATE_KEY, &new_log)
            .await?;
        self.state
            .set_typed(IDENTITY_PROFILE_STATE_KEY, &new_profile)
            .await?;
        let mut guard = self
            .identity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(LiveIdentity {
            log: new_log.clone(),
            profile: new_profile.clone(),
            signing_key: new_signing_key,
        });
        drop(guard);
        tracing::info!(
            machine_id = %verified.machine_id,
            active_seq = verified.active_seq,
            profile_version = new_profile.profile.version,
            "identity key rotation applied"
        );

        Ok(IdentitySnapshot {
            machine_id: verified.machine_id,
            log: new_log,
            profile: new_profile,
            proof: None,
        })
    }
}

pub(super) fn validate_challenge_nonce(nonce: &str) -> Result<()> {
    let trimmed = nonce.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(KernelError::InvalidArgument(
            "challenge nonce must be between 1 and 128 characters".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KernelError::InvalidArgument(
            "challenge nonce must not contain control characters".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn clean_endpoints(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim().trim_end_matches('/');
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn apply_string_patch(slot: &mut Option<String>, patch: FieldPatch<String>) {
    match patch {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => *slot = None,
        FieldPatch::Set(val) => {
            let trimmed = val.trim();
            *slot = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
    }
}
