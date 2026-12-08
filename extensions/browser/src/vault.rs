// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-master-key AEAD web credential vault (`credentials.vault`, `XChaCha20-Poly1305` +
//! `HKDF-SHA256`), domain-separated `PINCHTAB_STATE_KEY` derivation, and pure-Rust RFC 6238 TOTP
//! generation with zero plaintext leakage to logs or LLM context.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use data_encoding::BASE32_NOPAD;
use hkdf::Hkdf;
use hmac::{Hmac, Mac as _};
use rand::Rng as _;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::contract::{BrowserError, CredentialSetRequest, CredentialSummary, Result, SecretField};
use crate::layout::{BrowserLayout, ensure_dir_0700, validate_identifier};
use crate::security::validate_domain_pattern;

const MASTER_KEY_PREFIX: &str = "om-bmk-";
const VAULT_MAGIC: &[u8; 5] = b"OMBV\x01";
const STATE_MAGIC: &[u8; 5] = b"OMBS\x01";
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = VAULT_MAGIC.len() + NONCE_LEN;
const STATE_HEADER_LEN: usize = STATE_MAGIC.len() + NONCE_LEN;
const HKDF_SALT: &[u8] = b"o-machine-browser-master-key-v1";
const HKDF_INFO_VAULT: &[u8] = b"omachine:browser:vault:v1";
const HKDF_INFO_PINCHTAB_STATE: &[u8] = b"omachine:browser:state:v1";
const VAULT_AAD: &[u8] = b"omachine:browser:credentials.vault:v1";
const MAX_KEY_FILE_BYTES: u64 = 1_024;
const MAX_VAULT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const TOTP_PERIOD_SECS: u64 = 30;
const TOTP_DIGITS: u32 = 6;

type HmacSha1 = Hmac<Sha1>;

/// 256-bit root master key for `oms-ext-browser`, zeroized on drop and redacted in `Debug`.
#[derive(Clone)]
pub struct BrowserMasterKey(Zeroizing<[u8; 32]>);

impl fmt::Debug for BrowserMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BrowserMasterKey([REDACTED])")
    }
}

impl BrowserMasterKey {
    /// Generates a fresh CSPRNG 256-bit root key.
    #[must_use]
    pub fn generate() -> Self {
        let mut raw = Zeroizing::new([0_u8; 32]);
        rand::rng().fill_bytes(raw.as_mut());
        Self(raw)
    }

    /// Constructs from explicit 32-byte key material.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Encodes the key as `om-bmk-<base64url>` inside a zeroizing string.
    #[must_use]
    pub fn to_encoded(&self) -> Zeroizing<String> {
        let b64 = URL_SAFE_NO_PAD.encode(*self.0);
        Zeroizing::new(format!("{MASTER_KEY_PREFIX}{b64}"))
    }

    /// Parses either `om-bmk-<base64url>`, 64-char hex, raw 32-byte binary, or a 32+ byte secret phrase
    /// (hashed via SHA-256 only for arbitrary-length Docker secret strings >= 32 bytes).
    pub fn parse_file_bytes(raw: &[u8], path: &Path) -> Result<Self> {
        if raw.len() == 32 && std::str::from_utf8(raw).is_err() {
            let mut key = [0_u8; 32];
            key.copy_from_slice(raw);
            return Ok(Self::from_bytes(key));
        }

        let text = std::str::from_utf8(raw).map_err(|_| {
            BrowserError::Vault(format!(
                "master key file '{}' is neither raw 32-byte key nor UTF-8",
                path.display()
            ))
        })?;
        let trimmed = text.trim();
        if let Some(body) = trimmed.strip_prefix(MASTER_KEY_PREFIX) {
            let mut decoded = URL_SAFE_NO_PAD.decode(body).map_err(|err| {
                BrowserError::Vault(format!("invalid master key base64url: {err}"))
            })?;
            if decoded.len() != 32 {
                decoded.zeroize();
                return Err(BrowserError::Vault(format!(
                    "invalid master key length in '{}': expected 32 bytes",
                    path.display()
                )));
            }
            let mut key = [0_u8; 32];
            key.copy_from_slice(&decoded);
            decoded.zeroize();
            return Ok(Self::from_bytes(key));
        }
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut key = [0_u8; 32];
            for (i, chunk) in trimmed.as_bytes().as_chunks::<2>().0.iter().enumerate() {
                let hi = hex_nibble(chunk[0]).ok_or_else(|| {
                    BrowserError::Vault("invalid hex character in master key".to_owned())
                })?;
                let lo = hex_nibble(chunk[1]).ok_or_else(|| {
                    BrowserError::Vault("invalid hex character in master key".to_owned())
                })?;
                key[i] = (hi << 4) | lo;
            }
            return Ok(Self::from_bytes(key));
        }
        if trimmed.len() >= 32 {
            // Support standard 32+ char Docker secret passphrases deterministically.
            use sha2::Digest as _;
            let digest = Sha256::digest(trimmed.as_bytes());
            let mut key = [0_u8; 32];
            key.copy_from_slice(&digest);
            return Ok(Self::from_bytes(key));
        }

        Err(BrowserError::Vault(format!(
            "master key file '{}' must contain an '{MASTER_KEY_PREFIX}<base64url>' key, 64-char hex, or >=32-byte secret",
            path.display()
        )))
    }

    /// Loads an existing non-world-readable key file, or atomically generates `0600` when `create_if_missing == true`.
    pub fn load_or_init(path: &Path, create_if_missing: bool) -> Result<Self> {
        if let Some(bytes) = read_secret_file_checked(path, MAX_KEY_FILE_BYTES)? {
            return Self::parse_file_bytes(&bytes, path);
        }
        if !create_if_missing {
            return Err(BrowserError::Vault(format!(
                "configured master key file '{}' does not exist",
                path.display()
            )));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }
        let generated = Self::generate();
        let encoded = generated.to_encoded();
        let mut content = Zeroizing::new(format!("{}\n", *encoded));
        write_file_atomic_0600(path, content.as_bytes())?;
        content.zeroize();
        Ok(generated)
    }

    /// Derives a 32-byte domain-separated subkey via `HKDF-SHA256`.
    pub fn derive_subkey(&self, info: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), self.0.as_slice());
        let mut out = Zeroizing::new([0_u8; 32]);
        hk.expand(info, out.as_mut())
            .map_err(|err| BrowserError::Vault(format!("HKDF expansion failed: {err}")))?;
        Ok(out)
    }

    /// Derives the hex-encoded 256-bit `PINCHTAB_STATE_KEY` strictly separated from the vault key.
    pub fn derive_pinchtab_state_key(&self) -> Result<Zeroizing<String>> {
        let sub = self.derive_subkey(HKDF_INFO_PINCHTAB_STATE)?;
        let mut hex = String::with_capacity(64);
        for b in sub.as_ref() {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        Ok(Zeroizing::new(hex))
    }

    /// Encrypts an exported browser state payload under `HKDF("omachine:browser:state:v1")` with
    /// `name` bound into the AEAD associated data so state files cannot be swapped across names.
    pub fn encrypt_state(&self, name: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        validate_identifier(name, "state")?;
        let sub = self.derive_subkey(HKDF_INFO_PINCHTAB_STATE)?;
        let cipher = XChaCha20Poly1305::new((&*sub).into());
        let mut nonce_bytes = [0_u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = XNonce::from(nonce_bytes);
        let aad = format!("omachine:browser:state:v1:{name}");
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|err| BrowserError::Vault(format!("state encryption failed: {err}")))?;
        let mut out = Vec::with_capacity(STATE_HEADER_LEN + ciphertext.len());
        out.extend_from_slice(STATE_MAGIC);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypts a browser state snapshot previously sealed with [`Self::encrypt_state`].
    pub fn decrypt_state(&self, name: &str, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        validate_identifier(name, "state")?;
        if raw.len() < STATE_HEADER_LEN || &raw[..STATE_MAGIC.len()] != STATE_MAGIC {
            return Err(BrowserError::Vault(format!(
                "corrupted or unsupported browser state header for '{name}'"
            )));
        }
        let sub = self.derive_subkey(HKDF_INFO_PINCHTAB_STATE)?;
        let cipher = XChaCha20Poly1305::new((&*sub).into());
        let mut nonce_bytes = [0_u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(&raw[STATE_MAGIC.len()..STATE_HEADER_LEN]);
        let nonce = XNonce::from(nonce_bytes);
        let aad = format!("omachine:browser:state:v1:{name}");
        let plaintext = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &raw[STATE_HEADER_LEN..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                BrowserError::Vault(format!(
                    "failed to decrypt browser state '{name}' (wrong master key or tampered file)"
                ))
            })?;
        Ok(Zeroizing::new(plaintext))
    }
}

/// Stored encrypted credential record (redacted `Debug`, zeroized on drop).
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct StoredCredential {
    id: String,
    domains: Vec<String>,
    username: String,
    password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    totp_secret: Option<String>,
    #[zeroize(skip)]
    updated_at_ms: i64,
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredential")
            .field("id", &self.id)
            .field("domains", &self.domains)
            .field("has_totp", &self.totp_secret.is_some())
            .field("updated_at_ms", &self.updated_at_ms)
            .finish_non_exhaustive()
    }
}

/// Resolved secret value ready for single-shot CDP/PinchTab injection (zeroized on drop).
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct ResolvedSecretFill {
    /// Allowed HTTPS domain patterns bound to this credential.
    pub domains: Vec<String>,
    /// Resolved plaintext string (username, password, or 6-digit RFC 6238 TOTP code).
    pub value: Zeroizing<String>,
}

impl fmt::Debug for ResolvedSecretFill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedSecretFill")
            .field("domains", &self.domains)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// AEAD-encrypted web credential vault (`credentials.vault`) with in-memory zeroized cache.
pub struct BrowserCredentialVault {
    vault_path: PathBuf,
    master_key: BrowserMasterKey,
    entries: RwLock<BTreeMap<String, StoredCredential>>,
}

impl fmt::Debug for BrowserCredentialVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.read().map_or(0, |guard| guard.len());
        f.debug_struct("BrowserCredentialVault")
            .field("vault_path", &self.vault_path)
            .field("entries_count", &count)
            .finish_non_exhaustive()
    }
}

impl BrowserCredentialVault {
    /// Opens or initializes `<layout>/credentials.vault` using `master_key_file` (or auto-generated
    /// `<layout>/master.key` when omitted).
    pub fn open(layout: &BrowserLayout, master_key_file: Option<&Path>) -> Result<Self> {
        let (key_path, create_if_missing) = match master_key_file {
            Some(path) => (path.to_path_buf(), false),
            None => (layout.default_master_key_path(), true),
        };
        let master_key = BrowserMasterKey::load_or_init(&key_path, create_if_missing)?;
        Self::open_with_key(layout.credentials_vault_path(), master_key)
    }

    /// Opens or initializes an AEAD vault at `vault_path` with an explicit [`BrowserMasterKey`].
    pub fn open_with_key(vault_path: PathBuf, master_key: BrowserMasterKey) -> Result<Self> {
        let entries = if let Some(ciphertext) =
            read_secret_file_checked(&vault_path, MAX_VAULT_FILE_BYTES)?
        {
            decrypt_vault_map(&master_key, &ciphertext)?
        } else {
            BTreeMap::new()
        };

        Ok(Self {
            vault_path,
            master_key,
            entries: RwLock::new(entries),
        })
    }

    /// Derives the domain-separated `PINCHTAB_STATE_KEY` for encrypted `PinchTab` state snapshots.
    pub fn derive_pinchtab_state_key(&self) -> Result<Zeroizing<String>> {
        self.master_key.derive_pinchtab_state_key()
    }

    /// Returns sorted redacted summaries (`id`, `domains`, `has_totp`, `updated_at_ms`).
    #[must_use]
    pub fn list_summaries(&self) -> Vec<CredentialSummary> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .map(|entry| CredentialSummary {
                id: entry.id.clone(),
                domains: entry.domains.clone(),
                has_totp: entry.totp_secret.is_some(),
                updated_at_ms: entry.updated_at_ms,
            })
            .collect()
    }

    /// Number of credentials currently stored.
    #[must_use]
    pub fn count(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Upserts a validated credential entry and atomically persists the encrypted `0600` vault.
    pub fn upsert(&self, req: CredentialSetRequest) -> Result<CredentialSummary> {
        validate_identifier(&req.id, "credential")?;
        if req.domains.is_empty() {
            return Err(BrowserError::InvalidArgument(
                "credential requires at least one allowed domain pattern".to_owned(),
            ));
        }
        let mut normalized_domains = Vec::with_capacity(req.domains.len());
        for d in &req.domains {
            let norm = validate_domain_pattern(d)?;
            if !normalized_domains.contains(&norm) {
                normalized_domains.push(norm);
            }
        }
        if req.username.is_empty() && req.password.is_empty() && req.totp_secret.is_none() {
            return Err(BrowserError::InvalidArgument(
                "credential must supply username, password, or totp_secret".to_owned(),
            ));
        }
        let totp_secret = match req.totp_secret {
            Some(raw) => {
                let cleaned = normalize_base32_secret(&raw)?;
                // Verify Base32 decoding eagerly so malformed TOTP seeds fail at write time.
                let _ = decode_base32_secret(&cleaned)?;
                Some(cleaned)
            }
            None => None,
        };

        let now_ms = unix_now_ms();
        let stored = StoredCredential {
            id: req.id.clone(),
            domains: normalized_domains.clone(),
            username: req.username,
            password: req.password,
            totp_secret: totp_secret.clone(),
            updated_at_ms: now_ms,
        };
        let summary = CredentialSummary {
            id: req.id.clone(),
            domains: normalized_domains,
            has_totp: totp_secret.is_some(),
            updated_at_ms: now_ms,
        };

        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = guard.insert(req.id.clone(), stored);
        if let Err(err) = self.persist_locked(&guard) {
            if let Some(old) = prev {
                guard.insert(req.id, old);
            } else {
                guard.remove(&req.id);
            }
            return Err(err);
        }
        Ok(summary)
    }

    /// Removes `id` from the encrypted vault, returning `true` if it existed.
    pub fn delete(&self, id: &str) -> Result<bool> {
        validate_identifier(id, "credential")?;
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(removed) = guard.remove(id) else {
            return Ok(false);
        };
        if let Err(err) = self.persist_locked(&guard) {
            guard.insert(id.to_owned(), removed);
            return Err(err);
        }
        Ok(true)
    }

    /// Resolves `field` for `credential_id` at `unix_secs` into a zeroizing buffer alongside its
    /// bound `domains` so callers must validate the live page origin before injection.
    pub fn resolve_fill(
        &self,
        credential_id: &str,
        field: SecretField,
        unix_secs: u64,
    ) -> Result<ResolvedSecretFill> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(credential_id).ok_or_else(|| {
            BrowserError::NotFound(format!("unknown credential '{credential_id}'"))
        })?;

        let value = match field {
            SecretField::Username => Zeroizing::new(entry.username.clone()),
            SecretField::Password => {
                if entry.password.is_empty() {
                    return Err(BrowserError::InvalidArgument(format!(
                        "credential '{credential_id}' has no password configured"
                    )));
                }
                Zeroizing::new(entry.password.clone())
            }
            SecretField::Totp => {
                let seed = entry.totp_secret.as_deref().ok_or_else(|| {
                    BrowserError::InvalidArgument(format!(
                        "credential '{credential_id}' has no TOTP secret configured"
                    ))
                })?;
                let code =
                    generate_totp_sha1_base32(seed, unix_secs, TOTP_PERIOD_SECS, TOTP_DIGITS)?;
                Zeroizing::new(code)
            }
        };

        Ok(ResolvedSecretFill {
            domains: entry.domains.clone(),
            value,
        })
    }

    fn persist_locked(&self, entries: &BTreeMap<String, StoredCredential>) -> Result<()> {
        let ciphertext = encrypt_vault_map(&self.master_key, entries)?;
        write_file_atomic_0600(&self.vault_path, &ciphertext)
    }
}

/// Computes an RFC 6238 TOTP code using HMAC-SHA1 over raw secret bytes.
///
/// Source: RFC 6238 — TOTP: Time-Based One-Time Password Algorithm
/// (<https://datatracker.ietf.org/doc/html/rfc6238>).
pub fn generate_totp_sha1_raw(
    secret: &[u8],
    unix_secs: u64,
    period_secs: u64,
    digits: u32,
) -> Result<String> {
    if secret.is_empty() || period_secs == 0 || !(6..=8).contains(&digits) {
        return Err(BrowserError::InvalidArgument(
            "invalid TOTP parameters".to_owned(),
        ));
    }
    let counter = (unix_secs / period_secs).to_be_bytes();
    let mut mac = HmacSha1::new_from_slice(secret)
        .map_err(|err| BrowserError::Vault(format!("HMAC-SHA1 init failed: {err}")))?;
    mac.update(&counter);
    let hash = mac.finalize().into_bytes();
    let offset = usize::from(hash[hash.len() - 1] & 0x0f);
    let binary = u32::from_be_bytes([
        hash[offset] & 0x7f,
        hash[offset + 1],
        hash[offset + 2],
        hash[offset + 3],
    ]);
    let modulo = 10_u32.pow(digits);
    let code = binary % modulo;
    Ok(format!("{code:0width$}", width = digits as usize))
}

/// Computes an RFC 6238 TOTP code from a Base32-encoded secret string (ignores spaces/hyphens/`=`).
pub fn generate_totp_sha1_base32(
    base32_secret: &str,
    unix_secs: u64,
    period_secs: u64,
    digits: u32,
) -> Result<String> {
    let normalized = normalize_base32_secret(base32_secret)?;
    let decoded = decode_base32_secret(&normalized)?;
    generate_totp_sha1_raw(&decoded, unix_secs, period_secs, digits)
}

fn normalize_base32_secret(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-' && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "TOTP secret must not be empty".to_owned(),
        ));
    }
    Ok(cleaned)
}

fn decode_base32_secret(normalized: &str) -> Result<Zeroizing<Vec<u8>>> {
    let decoded = BASE32_NOPAD.decode(normalized.as_bytes()).map_err(|err| {
        BrowserError::InvalidArgument(format!("invalid Base32 TOTP secret: {err}"))
    })?;
    if decoded.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "decoded TOTP secret is empty".to_owned(),
        ));
    }
    Ok(Zeroizing::new(decoded))
}

fn encrypt_vault_map(
    master_key: &BrowserMasterKey,
    entries: &BTreeMap<String, StoredCredential>,
) -> Result<Vec<u8>> {
    let subkey = master_key.derive_subkey(HKDF_INFO_VAULT)?;
    let cipher = XChaCha20Poly1305::new((&*subkey).into());
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from(nonce_bytes);

    let plaintext = Zeroizing::new(
        serde_json::to_vec(entries)
            .map_err(|err| BrowserError::Vault(format!("serialize vault failed: {err}")))?,
    );
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: VAULT_AAD,
            },
        )
        .map_err(|_| BrowserError::Vault("AEAD vault encryption failed".to_owned()))?;

    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_vault_map(
    master_key: &BrowserMasterKey,
    raw: &[u8],
) -> Result<BTreeMap<String, StoredCredential>> {
    if raw.len() < HEADER_LEN || &raw[..VAULT_MAGIC.len()] != VAULT_MAGIC {
        return Err(BrowserError::Vault(
            "corrupted or unsupported browser credentials vault header".to_owned(),
        ));
    }
    let subkey = master_key.derive_subkey(HKDF_INFO_VAULT)?;
    let cipher = XChaCha20Poly1305::new((&*subkey).into());
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&raw[VAULT_MAGIC.len()..HEADER_LEN]);
    let nonce = XNonce::from(nonce_bytes);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &raw[HEADER_LEN..],
                    aad: VAULT_AAD,
                },
            )
            .map_err(|_| {
                BrowserError::Vault(
                    "failed to decrypt credentials.vault (wrong master key or tampered file)"
                        .to_owned(),
                )
            })?,
    );
    serde_json::from_slice(&plaintext)
        .map_err(|err| BrowserError::Vault(format!("invalid vault JSON payload: {err}")))
}

pub(crate) fn read_secret_file_checked(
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
    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(BrowserError::Io(err)),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(BrowserError::Vault(format!(
            "secret path '{}' is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o007 != 0 {
            return Err(BrowserError::Vault(format!(
                "secret file '{}' has world-accessible permissions {:04o}; expected 0600 or 0400/0440",
                path.display(),
                mode
            )));
        }
    }
    if meta.len() > max_bytes {
        return Err(BrowserError::Vault(format!(
            "secret file '{}' exceeds maximum size ({} > {max_bytes} bytes)",
            path.display(),
            meta.len()
        )));
    }
    let cap = usize::try_from(meta.len()).unwrap_or(0);
    let mut buf = Zeroizing::new(Vec::with_capacity(cap));
    file.read_to_end(&mut buf)?;
    Ok(Some(buf))
}

pub(crate) fn write_file_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_dir_0700(parent)?;
    let mut suffix = [0_u8; 8];
    rand::rng().fill_bytes(&mut suffix);
    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("secret"),
        URL_SAFE_NO_PAD.encode(suffix)
    );
    let tmp_path = parent.join(tmp_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unix_now_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}
