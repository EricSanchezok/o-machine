// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-isolated cryptographic [`Keystore`] managing the `0600`-protected Ed25519 hot signing key
//! (`signing.key`), verifiable `identity_log.json`, and signed `identity_profile.json`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kernel::identity::{
    RecoveryKey, SigningKeySecret, generate_identity, rotate_identity, sign_profile,
    verify_identity_log, verify_signed_profile,
};
use proto::identity::{FieldPatch, IdentityLog, IdentityProfilePatch, SignedIdentityProfile};
use rand::Rng as _;
use zeroize::{Zeroize, Zeroizing};

use host::fs::{
    ensure_secure_dir, verify_secret_file_permissions, write_json_atomic, write_secret_0600_atomic,
};

use crate::error::{Result, ServerError};
use crate::layout::ServerLayout;

/// Filename of the `0600`-protected Ed25519 online signing private key.
pub const SIGNING_KEY_FILE: &str = "signing.key";
/// Filename of the `0600`-protected Ed25519 Iroh QUIC transport private key (separate from KERI identity).
pub const IROH_KEY_FILE: &str = "iroh.key";
/// Filename of the public hash-chained [`IdentityLog`].
pub const IDENTITY_LOG_FILE: &str = "identity_log.json";
/// Filename of the public [`SignedIdentityProfile`].
pub const IDENTITY_PROFILE_FILE: &str = "identity_profile.json";

const HOT_KEY_PREFIX: &str = "om-key-";
const IROH_KEY_PREFIX: &str = "om-iroh-";

/// Loaded, verified server identity material ready for `Gateway::install_identity`.
#[derive(Debug)]
pub struct LoadedIdentity {
    /// Verified hash-chained key history.
    pub log: IdentityLog,
    /// Verified signed mutable profile.
    pub profile: SignedIdentityProfile,
    /// Zeroized-on-drop online Ed25519 signing private key.
    pub signing_key: SigningKeySecret,
}

/// Outcome of [`Keystore::load_or_init`], carrying a one-time offline [`RecoveryKey`] strictly on
/// first initialization (never persisted to server disk).
#[derive(Debug)]
pub struct KeystoreLoadOutcome {
    /// Loaded or freshly generated identity material.
    pub identity: LoadedIdentity,
    /// Present ONLY when a brand-new identity was generated; must be shown once to the operator.
    pub recovery_key: Option<RecoveryKey>,
}

/// Outcome of an offline [`Keystore::rotate_offline`] key-rotation/recovery transition.
#[derive(Debug)]
pub struct RotatedKeystore {
    /// Updated [`IdentityLog`] preserving the exact same `MachineId`.
    pub log: IdentityLog,
    /// Re-signed [`SignedIdentityProfile`] authenticated by the replacement hot key.
    pub profile: SignedIdentityProfile,
    /// Fresh one-time offline [`RecoveryKey`] pre-committed for the *next* rotation.
    pub recovery_key: RecoveryKey,
}

/// Domain handle encapsulating all cryptographic identity files inside an isolated `identity/` directory.
#[derive(Debug, Clone)]
pub struct Keystore {
    identity_dir: PathBuf,
}

impl Keystore {
    /// Creates a [`Keystore`] handle rooted directly at `identity_dir`.
    #[must_use]
    pub fn new(identity_dir: impl Into<PathBuf>) -> Self {
        Self {
            identity_dir: identity_dir.into(),
        }
    }

    /// Creates a [`Keystore`] handle pointing at [`ServerLayout::identity_dir`] (`<root>/identity`).
    #[must_use]
    pub fn from_layout(layout: &ServerLayout) -> Self {
        Self::new(layout.identity_dir().to_path_buf())
    }

    /// Returns the isolated `identity/` directory backing this keystore.
    #[inline]
    #[must_use]
    pub fn identity_dir(&self) -> &Path {
        &self.identity_dir
    }

    /// Returns `true` when all three identity keystore files exist under `identity_dir`.
    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.signing_key_path().exists()
            && self.identity_log_path().exists()
            && self.identity_profile_path().exists()
    }

    /// Initializes a brand-new identity keystore (`0700` dir, `0600` `signing.key`), refusing to
    /// overwrite an existing keystore unless `force` is `true`.
    pub fn init(
        &self,
        now_ms: i64,
        display_name: Option<String>,
        handle: Option<String>,
        endpoints: Vec<String>,
        force: bool,
    ) -> Result<(LoadedIdentity, RecoveryKey)> {
        if !force && self.is_initialized() {
            return Err(ServerError::Keystore(format!(
                "identity keystore already exists at '{}' (pass --force to re-initialize)",
                self.identity_dir.display()
            )));
        }
        ensure_secure_dir(&self.identity_dir)?;

        let generated = generate_identity(
            now_ms,
            normalize_optional_string(display_name),
            normalize_optional_string(handle),
            dedup_endpoints(endpoints),
        );
        write_signing_key_0600(&self.signing_key_path(), &generated.signing_key)?;
        write_json_atomic(&self.identity_log_path(), &generated.log)?;
        write_json_atomic(&self.identity_profile_path(), &generated.profile)?;

        Ok((
            LoadedIdentity {
                log: generated.log,
                profile: generated.profile,
                signing_key: generated.signing_key,
            },
            generated.recovery_key,
        ))
    }

    /// Loads and cryptographically verifies the keystore, enforcing strict `0600` Unix permissions
    /// on `signing.key`.
    pub fn load(&self) -> Result<LoadedIdentity> {
        let signing_key = read_signing_key_0600(&self.signing_key_path())?;
        let log: IdentityLog = read_json(&self.identity_log_path())?;
        let profile: SignedIdentityProfile = read_json(&self.identity_profile_path())?;

        let verified = verify_identity_log(&log)?;
        if signing_key.public_key_bytes() != verified.active_signing_key {
            return Err(ServerError::Keystore(
                "signing.key does not match the active Ed25519 public key in identity_log.json"
                    .to_owned(),
            ));
        }
        verify_signed_profile(&verified, &profile)?;

        Ok(LoadedIdentity {
            log,
            profile,
            signing_key,
        })
    }

    /// Loads and verifies `identity_log.json` and `identity_profile.json` offline without reading
    /// `signing.key`.
    pub fn load_public(&self) -> Result<(IdentityLog, SignedIdentityProfile)> {
        let log: IdentityLog = read_json(&self.identity_log_path())?;
        let profile: SignedIdentityProfile = read_json(&self.identity_profile_path())?;
        let verified = verify_identity_log(&log)?;
        verify_signed_profile(&verified, &profile)?;
        Ok((log, profile))
    }

    /// Loads an existing keystore or initializes a fresh identity when `<data_dir>` has none yet.
    pub fn load_or_init(&self, now_ms: i64, endpoints: Vec<String>) -> Result<KeystoreLoadOutcome> {
        if self.is_initialized() {
            let identity = self.load()?;
            return Ok(KeystoreLoadOutcome {
                identity,
                recovery_key: None,
            });
        }
        let (identity, recovery_key) = self.init(now_ms, None, None, endpoints, false)?;
        Ok(KeystoreLoadOutcome {
            identity,
            recovery_key: Some(recovery_key),
        })
    }

    /// Atomically persists an updated [`SignedIdentityProfile`] to `identity_profile.json`.
    pub fn persist_profile(&self, profile: &SignedIdentityProfile) -> Result<()> {
        ensure_secure_dir(&self.identity_dir)?;
        write_json_atomic(&self.identity_profile_path(), profile)?;
        Ok(())
    }

    /// Atomically persists a rotated `0600` Ed25519 hot signing key, updated [`IdentityLog`], and
    /// re-signed [`SignedIdentityProfile`] to `identity/`.
    pub fn persist_rotation(
        &self,
        log: &IdentityLog,
        profile: &SignedIdentityProfile,
        signing_key: &SigningKeySecret,
    ) -> Result<()> {
        ensure_secure_dir(&self.identity_dir)?;
        write_signing_key_0600(&self.signing_key_path(), signing_key)?;
        write_json_atomic(&self.identity_log_path(), log)?;
        write_json_atomic(&self.identity_profile_path(), profile)?;
        Ok(())
    }

    /// Applies an [`IdentityProfilePatch`] offline using the `0600` signing key, increments
    /// `profile.version`, re-signs, and atomically updates `identity_profile.json`.
    pub fn update_profile_offline(
        &self,
        patch: &IdentityProfilePatch,
        now_ms: i64,
    ) -> Result<SignedIdentityProfile> {
        let loaded = self.load()?;
        let mut next = loaded.profile.profile;
        apply_string_patch(&mut next.display_name, &patch.display_name);
        apply_string_patch(&mut next.handle, &patch.handle);
        if let Some(endpoints) = &patch.endpoints {
            let managed_endpoint = next
                .endpoints
                .iter()
                .find(|uri| proto::is_iroh_endpoint(uri));
            next.endpoints =
                replacement_profile_endpoints(endpoints, managed_endpoint.map(String::as_str))
                    .map_err(ServerError::Validation)?;
        }
        next.version = next.version.saturating_add(1);
        next.updated_at = now_ms;

        let signed = sign_profile(&loaded.signing_key, next);
        self.persist_profile(&signed)?;
        Ok(signed)
    }

    /// Performs offline KERI pre-rotation using the operator's cold [`RecoveryKey`], atomically
    /// replacing `0600` `signing.key`, appending the `Rotate` event to `identity_log.json`, and
    /// re-signing `identity_profile.json` while preserving `MachineId`.
    pub fn rotate_offline(
        &self,
        recovery_key: &RecoveryKey,
        now_ms: i64,
    ) -> Result<RotatedKeystore> {
        let (current_log, current_profile) = self.load_public()?;
        let rotated = rotate_identity(&current_log, recovery_key, now_ms)?;

        let mut next_profile = current_profile.profile;
        next_profile.version = next_profile.version.saturating_add(1);
        next_profile.updated_at = now_ms;
        let signed_profile = sign_profile(&rotated.signing_key, next_profile);

        self.persist_rotation(&rotated.log, &signed_profile, &rotated.signing_key)?;

        Ok(RotatedKeystore {
            log: rotated.log,
            profile: signed_profile,
            recovery_key: rotated.recovery_key,
        })
    }

    /// Loads the `0600`-protected 32-byte Ed25519 Iroh transport key (`identity/iroh.key`),
    /// generating and persisting it atomically if absent.
    pub fn load_or_init_iroh_key(&self) -> Result<Zeroizing<[u8; 32]>> {
        let path = self.iroh_key_path();
        if path.exists() {
            return read_iroh_key_0600(&path);
        }
        ensure_secure_dir(&self.identity_dir)?;
        let mut secret = Zeroizing::new([0_u8; 32]);
        rand::rng().fill_bytes(secret.as_mut());
        write_iroh_key_0600(&path, &secret)?;
        Ok(secret)
    }

    /// Read-only inspection of `identity/iroh.key` (returns `Ok(None)` when absent; never writes).
    pub fn load_iroh_key_readonly(&self) -> Result<Option<Zeroizing<[u8; 32]>>> {
        let path = self.iroh_key_path();
        if !path.exists() {
            return Ok(None);
        }
        read_iroh_key_0600(&path).map(Some)
    }

    /// Reconciles the server's live optional `iroh://` endpoint into `loaded.profile.profile.endpoints`,
    /// preserving all non-`iroh://` endpoints in order and re-signing + persisting ONLY when the
    /// endpoint list actually changed (zero profile version churn across normal restarts).
    pub fn sync_iroh_endpoint(
        &self,
        mut loaded: LoadedIdentity,
        live_iroh_uri: Option<&str>,
        now_ms: i64,
    ) -> Result<LoadedIdentity> {
        let mut next_endpoints = loaded.profile.profile.endpoints.clone();
        reconcile_iroh_endpoint(&mut next_endpoints, live_iroh_uri);
        if next_endpoints == loaded.profile.profile.endpoints {
            return Ok(loaded);
        }
        let mut next_profile = loaded.profile.profile;
        next_profile.endpoints = next_endpoints;
        next_profile.version = next_profile.version.saturating_add(1);
        next_profile.updated_at = now_ms;
        let signed = sign_profile(&loaded.signing_key, next_profile);
        self.persist_profile(&signed)?;
        loaded.profile = signed;
        Ok(loaded)
    }

    /// Returns the path to `identity/iroh.key`.
    #[must_use]
    pub fn iroh_key_path(&self) -> PathBuf {
        self.identity_dir.join(IROH_KEY_FILE)
    }

    fn signing_key_path(&self) -> PathBuf {
        self.identity_dir.join(SIGNING_KEY_FILE)
    }

    fn identity_log_path(&self) -> PathBuf {
        self.identity_dir.join(IDENTITY_LOG_FILE)
    }

    fn identity_profile_path(&self) -> PathBuf {
        self.identity_dir.join(IDENTITY_PROFILE_FILE)
    }
}

fn write_signing_key_0600(path: &Path, secret: &SigningKeySecret) -> Result<()> {
    let mut encoded = format!(
        "{HOT_KEY_PREFIX}{}\n",
        URL_SAFE_NO_PAD.encode(secret.as_bytes())
    );
    let res = write_secret_0600_atomic(path, encoded.as_bytes());
    encoded.zeroize();
    res?;
    Ok(())
}

fn read_signing_key_0600(path: &Path) -> Result<SigningKeySecret> {
    verify_secret_file_permissions(path).map_err(|err| ServerError::Keystore(err.to_string()))?;
    let mut raw = fs::read_to_string(path)
        .map_err(|err| ServerError::Keystore(format!("cannot read '{}': {err}", path.display())))?;
    let parsed = (|| -> Result<SigningKeySecret> {
        let trimmed = raw.trim();
        let Some(body) = trimmed.strip_prefix(HOT_KEY_PREFIX) else {
            return Err(ServerError::Keystore(format!(
                "invalid signing key header in '{}' (expected '{HOT_KEY_PREFIX}...')",
                path.display()
            )));
        };
        let mut bytes = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|err| ServerError::Keystore(format!("invalid signing key encoding: {err}")))?;
        if bytes.len() != 32 {
            bytes.zeroize();
            return Err(ServerError::Keystore(
                "invalid signing key byte length (expected 32)".to_owned(),
            ));
        }
        let mut arr = [0_u8; 32];
        arr.copy_from_slice(&bytes);
        bytes.zeroize();
        Ok(SigningKeySecret::from_bytes(arr))
    })();
    raw.zeroize();
    parsed
}

fn write_iroh_key_0600(path: &Path, secret: &[u8; 32]) -> Result<()> {
    let mut encoded = format!("{IROH_KEY_PREFIX}{}\n", URL_SAFE_NO_PAD.encode(secret));
    let res = write_secret_0600_atomic(path, encoded.as_bytes());
    encoded.zeroize();
    res?;
    Ok(())
}

fn read_iroh_key_0600(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    verify_secret_file_permissions(path).map_err(|err| ServerError::Keystore(err.to_string()))?;
    let mut raw = fs::read_to_string(path)
        .map_err(|err| ServerError::Keystore(format!("cannot read '{}': {err}", path.display())))?;
    let parsed = (|| -> Result<Zeroizing<[u8; 32]>> {
        let trimmed = raw.trim();
        let Some(body) = trimmed.strip_prefix(IROH_KEY_PREFIX) else {
            return Err(ServerError::Keystore(format!(
                "invalid Iroh transport key header in '{}' (expected '{IROH_KEY_PREFIX}...')",
                path.display()
            )));
        };
        let mut bytes = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|err| ServerError::Keystore(format!("invalid Iroh key encoding: {err}")))?;
        if bytes.len() != 32 {
            bytes.zeroize();
            return Err(ServerError::Keystore(
                "invalid Iroh transport key byte length (expected 32)".to_owned(),
            ));
        }
        let mut arr = Zeroizing::new([0_u8; 32]);
        arr.copy_from_slice(&bytes);
        bytes.zeroize();
        Ok(arr)
    })();
    raw.zeroize();
    parsed
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path)
        .map_err(|err| ServerError::Keystore(format!("cannot read '{}': {err}", path.display())))?;
    serde_json::from_slice(&bytes).map_err(|err| {
        ServerError::Keystore(format!("invalid JSON in '{}': {err}", path.display()))
    })
}

fn apply_string_patch(slot: &mut Option<String>, patch: &FieldPatch<String>) {
    match patch {
        FieldPatch::Unchanged => {}
        FieldPatch::Clear => *slot = None,
        FieldPatch::Set(val) => *slot = normalize_optional_string(Some(val.clone())),
    }
}

fn normalize_optional_string(val: Option<String>) -> Option<String> {
    val.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// A profile replacement can include the previous managed address. Only direct
/// addresses are operator-owned. The host supplies its own current transport address.
pub(crate) fn replacement_profile_endpoints(
    requested: &[String],
    managed: Option<&str>,
) -> std::result::Result<Vec<String>, String> {
    let mut direct = Vec::new();
    for endpoint in requested {
        if proto::is_iroh_endpoint(endpoint) {
            continue;
        }
        let normalized = gateway::protocol::normalize_direct_endpoint_url(endpoint)
            .map_err(|err| err.to_string())?;
        if !direct.contains(&normalized) {
            direct.push(normalized);
        }
    }
    reconcile_iroh_endpoint(&mut direct, managed);
    proto::pairing::prepare_pairing_endpoints(&direct).map_err(|err| err.to_string())?;
    Ok(direct)
}

/// The daemon owns Iroh addresses. Operator changes affect only the other endpoints.
pub(crate) fn reconcile_iroh_endpoint(endpoints: &mut Vec<String>, live_uri: Option<&str>) {
    endpoints.retain(|endpoint| !proto::is_iroh_endpoint(endpoint));
    if let Some(uri) = live_uri.map(str::trim).filter(|uri| !uri.is_empty()) {
        endpoints.push(uri.to_owned());
    }
}

fn dedup_endpoints(endpoints: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut cleaned = Vec::new();
    for raw in endpoints {
        let trimmed = raw.trim().trim_end_matches('/');
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            cleaned.push(trimmed.to_owned());
        }
    }
    cleaned
}
