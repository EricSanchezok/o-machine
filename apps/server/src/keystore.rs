// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-isolated identity keystore managing the `0600`-protected Ed25519 hot signing key
//! (`signing.key`), verifiable `identity_log.json`, and signed `identity_profile.json`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kernel::identity::{
    RecoveryKey, SigningKeySecret, generate_identity, rotate_identity, sign_profile,
    verify_identity_log, verify_signed_profile,
};
use proto::identity::{IdentityLog, SignedIdentityProfile};
use zeroize::Zeroize;

use crate::error::{Result, ServerError};

/// Filename of the `0600`-protected Ed25519 online signing private key.
pub const SIGNING_KEY_FILE: &str = "signing.key";
/// Filename of the public hash-chained [`IdentityLog`].
pub const IDENTITY_LOG_FILE: &str = "identity_log.json";
/// Filename of the public [`SignedIdentityProfile`].
pub const IDENTITY_PROFILE_FILE: &str = "identity_profile.json";

const HOT_KEY_PREFIX: &str = "om-key-";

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

/// Outcome of [`init_or_load_identity`], carrying a one-time offline [`RecoveryKey`] strictly on
/// first initialization (never persisted to server disk).
#[derive(Debug)]
pub struct InitOrLoadOutcome {
    /// Loaded or freshly generated identity material.
    pub identity: LoadedIdentity,
    /// Present ONLY when a brand-new identity was generated; must be shown once to the user.
    pub recovery_key: Option<RecoveryKey>,
}

/// Outcome of an offline [`rotate_offline`] key-rotation/recovery transition.
#[derive(Debug)]
pub struct RotatedKeystore {
    /// Updated [`IdentityLog`] preserving the exact same `MachineId`.
    pub log: IdentityLog,
    /// Re-signed [`SignedIdentityProfile`] authenticated by the replacement hot key.
    pub profile: SignedIdentityProfile,
    /// Fresh one-time offline [`RecoveryKey`] pre-committed for the *next* rotation.
    pub recovery_key: RecoveryKey,
}

/// Returns `true` when `<data_dir>` already contains an initialized identity keystore.
pub fn is_initialized(data_dir: &Path) -> bool {
    data_dir.join(SIGNING_KEY_FILE).exists()
        && data_dir.join(IDENTITY_LOG_FILE).exists()
        && data_dir.join(IDENTITY_PROFILE_FILE).exists()
}

/// Creates a brand-new identity keystore in `data_dir` (`0700` dir, `0600` `signing.key`),
/// refusing to overwrite an existing identity unless `force` is `true`.
pub fn init_identity(
    data_dir: &Path,
    now_ms: i64,
    display_name: Option<String>,
    handle: Option<String>,
    endpoints: Vec<String>,
    force: bool,
) -> Result<(LoadedIdentity, RecoveryKey)> {
    if !force && is_initialized(data_dir) {
        return Err(ServerError::Keystore(format!(
            "identity keystore already exists at '{}' (pass --force to re-initialize)",
            data_dir.display()
        )));
    }
    ensure_secure_dir(data_dir)?;

    let generated = generate_identity(now_ms, display_name, handle, endpoints);
    write_signing_key_0600(&data_dir.join(SIGNING_KEY_FILE), &generated.signing_key)?;
    write_json_atomic(&data_dir.join(IDENTITY_LOG_FILE), &generated.log)?;
    write_json_atomic(&data_dir.join(IDENTITY_PROFILE_FILE), &generated.profile)?;

    Ok((
        LoadedIdentity {
            log: generated.log,
            profile: generated.profile,
            signing_key: generated.signing_key,
        },
        generated.recovery_key,
    ))
}

/// Loads and cryptographically verifies an existing keystore, enforcing strict `0600` permissions
/// on `signing.key` on Unix platforms.
pub fn load_identity(data_dir: &Path) -> Result<LoadedIdentity> {
    let key_path = data_dir.join(SIGNING_KEY_FILE);
    let log_path = data_dir.join(IDENTITY_LOG_FILE);
    let profile_path = data_dir.join(IDENTITY_PROFILE_FILE);

    let signing_key = read_signing_key_0600(&key_path)?;
    let log: IdentityLog = read_json(&log_path)?;
    let profile: SignedIdentityProfile = read_json(&profile_path)?;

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

/// Loads public `identity_log.json` and `identity_profile.json` offline without touching `signing.key`.
pub fn load_public_identity(data_dir: &Path) -> Result<(IdentityLog, SignedIdentityProfile)> {
    let log: IdentityLog = read_json(&data_dir.join(IDENTITY_LOG_FILE))?;
    let profile: SignedIdentityProfile = read_json(&data_dir.join(IDENTITY_PROFILE_FILE))?;
    let verified = verify_identity_log(&log)?;
    verify_signed_profile(&verified, &profile)?;
    Ok((log, profile))
}

/// Loads an existing keystore or initializes a new one if `<data_dir>` has none yet.
pub fn init_or_load_identity(
    data_dir: &Path,
    now_ms: i64,
    display_name: Option<String>,
    handle: Option<String>,
    endpoints: Vec<String>,
) -> Result<InitOrLoadOutcome> {
    if is_initialized(data_dir) {
        let identity = load_identity(data_dir)?;
        return Ok(InitOrLoadOutcome {
            identity,
            recovery_key: None,
        });
    }
    let (identity, recovery_key) =
        init_identity(data_dir, now_ms, display_name, handle, endpoints, false)?;
    Ok(InitOrLoadOutcome {
        identity,
        recovery_key: Some(recovery_key),
    })
}

/// Atomically persists an updated [`SignedIdentityProfile`] to `<data_dir>/identity_profile.json`.
pub fn persist_profile(data_dir: &Path, profile: &SignedIdentityProfile) -> Result<()> {
    write_json_atomic(&data_dir.join(IDENTITY_PROFILE_FILE), profile)
}

/// Performs offline KERI pre-rotation using the user's cold [`RecoveryKey`], atomically replacing
/// `0600` `signing.key`, appending the `Rotate` event to `identity_log.json`, and re-signing
/// `identity_profile.json` at `version + 1` while keeping `MachineId` byte-identical.
pub fn rotate_offline(
    data_dir: &Path,
    recovery_key: &RecoveryKey,
    now_ms: i64,
) -> Result<RotatedKeystore> {
    let (current_log, current_profile) = load_public_identity(data_dir)?;
    let rotated = rotate_identity(&current_log, recovery_key, now_ms)?;

    let mut next_profile = current_profile.profile;
    next_profile.version = next_profile.version.saturating_add(1);
    next_profile.updated_at = now_ms;
    let signed_profile = sign_profile(&rotated.signing_key, next_profile);

    write_signing_key_0600(&data_dir.join(SIGNING_KEY_FILE), &rotated.signing_key)?;
    write_json_atomic(&data_dir.join(IDENTITY_LOG_FILE), &rotated.log)?;
    write_json_atomic(&data_dir.join(IDENTITY_PROFILE_FILE), &signed_profile)?;

    Ok(RotatedKeystore {
        log: rotated.log,
        profile: signed_profile,
        recovery_key: rotated.recovery_key,
    })
}

fn ensure_secure_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_signing_key_0600(path: &Path, secret: &SigningKeySecret) -> Result<()> {
    let tmp = temp_sibling(path);
    let mut encoded = format!(
        "{HOT_KEY_PREFIX}{}\n",
        URL_SAFE_NO_PAD.encode(secret.as_bytes())
    );
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    encoded.zeroize();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(ServerError::Io(err));
    }
    Ok(())
}

fn read_signing_key_0600(path: &Path) -> Result<SigningKeySecret> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = fs::metadata(path).map_err(|err| {
            ServerError::Keystore(format!("cannot stat '{}': {err}", path.display()))
        })?;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(ServerError::Keystore(format!(
                "insecure permissions {mode:04o} on '{}'; expected 0600 (chmod 600)",
                path.display()
            )));
        }
    }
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

fn write_json_atomic<T: serde::Serialize>(path: &Path, val: &T) -> Result<()> {
    let tmp = temp_sibling(path);
    let mut bytes = serde_json::to_vec_pretty(val)
        .map_err(|err| ServerError::Keystore(format!("serialize json failed: {err}")))?;
    bytes.push(b'\n');
    let res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(ServerError::Io(err));
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path)
        .map_err(|err| ServerError::Keystore(format!("cannot read '{}': {err}", path.display())))?;
    serde_json::from_slice(&bytes).map_err(|err| {
        ServerError::Keystore(format!("invalid JSON in '{}': {err}", path.display()))
    })
}

fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tmpfile");
    path.with_file_name(format!(".{name}.tmp.{}", std::process::id()))
}
