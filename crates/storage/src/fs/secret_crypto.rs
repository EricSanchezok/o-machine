// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Authenticated encryption (`XChaCha20-Poly1305` + `HKDF-SHA256` per-namespace subkeys + AAD),
//! zeroized [`SecretMasterKey`] management, and descriptor-safe (`O_NOFOLLOW` + `fstat` + `fchmod`)
//! secret file I/O with zero `unsafe` code.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use kernel::{KernelError, Result, StoreErrorKind};
use rand::Rng as _;
use sha2::Sha256;
use zeroize::{Zeroize as _, Zeroizing};

use super::{io_err, sync_dir_best_effort};

/// Canonical string prefix for encoded 256-bit [`SecretMasterKey`] values (`om-vk-<base64url>`).
pub const MASTER_KEY_PREFIX: &str = "om-vk-";

const VAULT_MAGIC: &[u8; 5] = b"OMSV\x01";
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = VAULT_MAGIC.len() + NONCE_LEN;
const HKDF_SALT: &[u8] = b"o-machine-fs-secret-store-v1";
const MAX_KEY_FILE_BYTES: u64 = 1024;

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// 256-bit master encryption key protecting [`crate::FsSecretStore`] vaults at rest.
///
/// Zeroized automatically on drop and redacted in [`fmt::Debug`].
#[derive(Clone)]
pub struct SecretMasterKey(Zeroizing<[u8; 32]>);

impl fmt::Debug for SecretMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretMasterKey([REDACTED])")
    }
}

impl SecretMasterKey {
    /// Generates a fresh 256-bit CSPRNG master key.
    #[must_use]
    pub fn generate() -> Self {
        let mut raw = Zeroizing::new([0_u8; 32]);
        rand::rng().fill_bytes(raw.as_mut());
        Self(raw)
    }

    /// Wraps an explicit 32-byte key.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Encodes the key as `om-vk-<43-char-base64url-nopad>` inside a zeroizing buffer.
    #[must_use]
    pub fn to_encoded(&self) -> Zeroizing<String> {
        let encoded = URL_SAFE_NO_PAD.encode(*self.0);
        Zeroizing::new(format!("{MASTER_KEY_PREFIX}{encoded}"))
    }

    /// Parses an encoded `om-vk-<base64url>` 256-bit master key string.
    pub fn parse_encoded(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix(MASTER_KEY_PREFIX).ok_or_else(|| {
            KernelError::InvalidArgument(format!(
                "invalid secret master key (expected '{MASTER_KEY_PREFIX}<base64url>' format)"
            ))
        })?;
        let mut decoded = URL_SAFE_NO_PAD.decode(body).map_err(|err| {
            KernelError::InvalidArgument(format!("invalid secret master key base64url: {err}"))
        })?;
        if decoded.len() != 32 {
            decoded.zeroize();
            return Err(KernelError::InvalidArgument(format!(
                "invalid secret master key length (expected 32 bytes, got {})",
                decoded.len()
            )));
        }
        let mut key = Zeroizing::new([0_u8; 32]);
        key.copy_from_slice(&decoded);
        decoded.zeroize();
        Ok(Self(key))
    }

    /// Loads an existing `0600` master key file strictly read-only (`O_NOFOLLOW` + `fstat`),
    /// returning `Ok(None)` when absent without creating any directory or key file.
    pub fn load_file_readonly(path: &Path) -> Result<Option<Self>> {
        let Some(bytes) = read_secret_file_nofollow(path, MAX_KEY_FILE_BYTES)? else {
            return Ok(None);
        };
        parse_key_bytes(&bytes, path).map(Some)
    }

    /// Loads an existing `0600` master key file at `path` (via `O_NOFOLLOW` + `fstat`), or
    /// atomically generates and persists a new `0600` key file if absent.
    pub fn load_or_init_file(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_secret_dir_secure(parent)?;
        }
        if let Some(bytes) = read_secret_file_nofollow(path, MAX_KEY_FILE_BYTES)? {
            return parse_key_bytes(&bytes, path);
        }

        let generated = Self::generate();
        let mut line = Zeroizing::new(format!("{}\n", generated.to_encoded().as_str()));
        match create_new_secret_file_0600(path, line.as_bytes()) {
            Ok(()) => {
                line.zeroize();
                if let Some(parent) = path.parent() {
                    sync_dir_best_effort(parent);
                }
                Ok(generated)
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                line.zeroize();
                let bytes = read_secret_file_nofollow(path, MAX_KEY_FILE_BYTES)?
                    .ok_or_else(|| io_err("re-read raced master key file", &err))?;
                parse_key_bytes(&bytes, path)
            }
            Err(err) => {
                line.zeroize();
                Err(io_err(
                    &format!("create master key file '{}'", path.display()),
                    &err,
                ))
            }
        }
    }

    fn derive_namespace_key(&self, namespace: &str) -> Result<Zeroizing<[u8; 32]>> {
        let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), &*self.0);
        let mut okm = Zeroizing::new([0_u8; 32]);
        let info = format!("ns:{namespace}");
        hk.expand(info.as_bytes(), okm.as_mut()).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("derive vault key for '{namespace}': {err}"),
            )
        })?;
        Ok(okm)
    }
}

fn parse_key_bytes(bytes: &[u8], path: &Path) -> Result<SecretMasterKey> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("corrupt master key file '{}': {err}", path.display()),
        )
    })?;
    SecretMasterKey::parse_encoded(text).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("invalid master key file '{}': {err}", path.display()),
        )
    })
}

/// Encrypts a namespace's secret map into the single-track `OMSV\x01` AEAD binary envelope.
pub(super) fn encrypt_namespace_map(
    master: &SecretMasterKey,
    namespace: &str,
    map: &BTreeMap<String, Zeroizing<String>>,
) -> Result<Zeroizing<Vec<u8>>> {
    let plain_refs: BTreeMap<&str, &str> =
        map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let plaintext = Zeroizing::new(serde_json::to_vec(&plain_refs).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize secret map for '{namespace}': {err}"),
        )
    })?);

    let subkey = master.derive_namespace_key(namespace)?;
    let cipher = XChaCha20Poly1305::new((&*subkey).into());
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from(nonce_bytes);
    let aad = vault_aad(namespace);

    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|err| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("encrypt secret vault '{namespace}': {err}"),
            )
        })?;

    let mut out = Zeroizing::new(Vec::with_capacity(HEADER_LEN + ciphertext.len()));
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Authenticates and decrypts an `OMSV\x01` vault file bound strictly to `namespace`.
pub(super) fn decrypt_namespace_map(
    master: &SecretMasterKey,
    namespace: &str,
    raw: &[u8],
    path: &Path,
) -> Result<BTreeMap<String, Zeroizing<String>>> {
    if raw.len() < HEADER_LEN + 16 || &raw[..VAULT_MAGIC.len()] != VAULT_MAGIC {
        return Err(KernelError::store(
            StoreErrorKind::Serialization,
            format!(
                "corrupt or unrecognized secret vault header in '{}'",
                path.display()
            ),
        ));
    }
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&raw[VAULT_MAGIC.len()..HEADER_LEN]);
    let nonce = XNonce::from(nonce_bytes);
    let ciphertext = &raw[HEADER_LEN..];

    let subkey = master.derive_namespace_key(namespace)?;
    let cipher = XChaCha20Poly1305::new((&*subkey).into());
    let aad = vault_aad(namespace);

    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                KernelError::store(
                    StoreErrorKind::Serialization,
                    format!(
                        "failed to authenticate secret vault '{}' (wrong master key, tampered bytes, or namespace mismatch)",
                        path.display()
                    ),
                )
            })?,
    );

    let mut decoded: BTreeMap<String, String> =
        serde_json::from_slice(&plaintext).map_err(|err| {
            KernelError::store(
                StoreErrorKind::Serialization,
                format!("corrupt secret vault JSON in '{}': {err}", path.display()),
            )
        })?;
    let mut out = BTreeMap::new();
    for (k, mut v) in std::mem::take(&mut decoded) {
        out.insert(k, Zeroizing::new(std::mem::take(&mut v)));
    }
    Ok(out)
}

fn vault_aad(namespace: &str) -> String {
    format!("o-machine:secret:v1:{namespace}")
}

/// Ensures `dir` exists as a non-symlink directory with owner-only permissions (`0700` on Unix,
/// protected current-user + SYSTEM DACL on Windows).
pub(super) fn ensure_secret_dir_secure(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(KernelError::store(
                    StoreErrorKind::Internal,
                    format!(
                        "secret directory '{}' must be a real directory (not a symlink or file)",
                        dir.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .map_err(|e| io_err(&format!("create secret directory '{}'", dir.display()), &e))?;
        }
        Err(err) => {
            return Err(io_err(
                &format!("stat secret directory '{}'", dir.display()),
                &err,
            ));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = fs::symlink_metadata(dir)
            .map_err(|err| io_err(&format!("stat secret directory '{}'", dir.display()), &err))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                format!("secret directory '{}' is a symlink", dir.display()),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|err| io_err(&format!("chmod 0700 '{}'", dir.display()), &err))?;
        }
    }

    #[cfg(windows)]
    apply_windows_owner_only_dacl(dir)?;

    Ok(())
}

/// Descriptor-safe secret file reader: rejects symlinks/reparse points atomically at open,
/// verifies `fstat` regular-file type, `0600` mode, and size cap on the open handle before reading.
pub(super) fn read_secret_file_nofollow(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    let file = match opts.open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                format!(
                    "refusing to follow symlink at secret file '{}'",
                    path.display()
                ),
            ));
        }
        Err(err) => {
            return Err(io_err(
                &format!("open secret file '{}'", path.display()),
                &err,
            ));
        }
    };

    let meta = file
        .metadata()
        .map_err(|err| io_err(&format!("fstat secret file '{}'", path.display()), &err))?;
    verify_open_secret_metadata(&meta, path, max_bytes)?;

    let cap = usize::try_from(meta.len()).unwrap_or(0);
    let mut buf = Zeroizing::new(Vec::with_capacity(cap));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| io_err(&format!("read secret file '{}'", path.display()), &err))?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "secret file '{}' exceeds maximum permitted size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    Ok(Some(buf))
}

fn verify_open_secret_metadata(meta: &fs::Metadata, path: &Path, max_bytes: u64) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                format!(
                    "refusing to read reparse point / symlink secret file '{}'",
                    path.display()
                ),
            ));
        }
    }
    if !meta.file_type().is_file() {
        return Err(KernelError::store(
            StoreErrorKind::Internal,
            format!("secret path '{}' is not a regular file", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                format!(
                    "secret file '{}' has insecure permissions {mode:04o} (expected 0600)",
                    path.display()
                ),
            ));
        }
    }
    if meta.len() > max_bytes {
        return Err(KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "secret file '{}' ({} bytes) exceeds maximum permitted size ({max_bytes} bytes)",
                path.display(),
                meta.len()
            ),
        ));
    }
    Ok(())
}

/// Atomically writes `bytes` to `target` via a `create_new` + `0600` + `fchmod` + `O_NOFOLLOW`
/// staging file inside `root`, `sync_all`, and atomic `rename`.
pub(super) fn write_secret_file_atomic_0600(
    root: &Path,
    target: &Path,
    bytes: &[u8],
) -> Result<()> {
    ensure_secret_dir_secure(root)?;
    let mut rand_suffix = [0_u8; 8];
    rand::rng().fill_bytes(&mut rand_suffix);
    let hex_suffix = URL_SAFE_NO_PAD.encode(rand_suffix);
    let tmp_path = root.join(format!(".vault.tmp.{}.{hex_suffix}", std::process::id()));
    let mut guard = TempFileGuard::new(tmp_path.clone());

    create_new_secret_file_0600(&tmp_path, bytes)
        .map_err(|err| io_err("write secret staging file", &err))?;

    fs::rename(&tmp_path, target).map_err(|err| {
        io_err(
            &format!("persist secret vault '{}'", target.display()),
            &err,
        )
    })?;
    guard.disarm();
    sync_dir_best_effort(root);
    Ok(())
}

fn create_new_secret_file_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `fchmod` on the open descriptor guarantees exact `0600` regardless of process `umask`.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    const fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
fn apply_windows_owner_only_dacl(dir: &Path) -> Result<()> {
    use std::process::Command;

    let whoami = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(|err| io_err("resolve current Windows user SID via whoami", &err))?;
    if !whoami.status.success() {
        return Err(KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "whoami /user failed with status {}: {}",
                whoami.status,
                String::from_utf8_lossy(&whoami.stderr).trim()
            ),
        ));
    }
    let stdout = String::from_utf8_lossy(&whoami.stdout);
    let sid = parse_whoami_csv_sid(&stdout).ok_or_else(|| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("unable to parse current user SID from whoami output: '{stdout}'"),
        )
    })?;

    let status = Command::new("icacls")
        .arg(dir)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg("*S-1-5-18:(OI)(CI)(F)")
        .arg(format!("*{sid}:(OI)(CI)(F)"))
        .output()
        .map_err(|err| io_err("apply owner-only DACL via icacls", &err))?;
    if !status.status.success() {
        return Err(KernelError::store(
            StoreErrorKind::Internal,
            format!(
                "icacls failed for '{}': {}",
                dir.display(),
                String::from_utf8_lossy(&status.stderr).trim()
            ),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn parse_whoami_csv_sid(csv_line: &str) -> Option<&str> {
    let line = csv_line.lines().find(|l| !l.trim().is_empty())?.trim();
    let (_, raw_sid) = line.rsplit_once(',')?;
    let sid = raw_sid.trim().trim_matches('"');
    (sid.starts_with("S-1-") && sid.len() > 6).then_some(sid)
}
