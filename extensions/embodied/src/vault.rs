// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Isolated AEAD-encrypted credential & token-hash vault (`embodied.vault`, `XChaCha20-Poly1305` +
//! `HKDF-SHA256`) for `oms-ext-embodied`:
//! - Stores remote Cerebellum API keys (zeroized in memory, write-only across Control Plane).
//! - Stores salted SHA-256 hashes of external Body Reverse-WS Bearer tokens with constant-time
//!   authentication (plaintext tokens are returned exactly once on `body.token_create`).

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
use hkdf::Hkdf;
use rand::Rng as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize, Zeroizing};

use crate::contract::{
    EmbodiedError, Result, validate_env_map, validate_identifier, validate_secret_env_update,
};
use crate::layout::{EmbodiedLayout, ensure_dir_0700};

const MASTER_KEY_PREFIX: &str = "om-emk-";
const BODY_TOKEN_PREFIX: &str = "om-bt-";
const VAULT_MAGIC: &[u8; 5] = b"OMEV\x01";
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = VAULT_MAGIC.len() + NONCE_LEN;
const HKDF_SALT: &[u8] = b"o-machine-embodied-master-key-v1";
const HKDF_INFO_VAULT: &[u8] = b"omachine:embodied:vault:v1";
const VAULT_AAD: &[u8] = b"omachine:embodied:embodied.vault:v1";
const MAX_KEY_FILE_BYTES: u64 = 1_024;
const MAX_VAULT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// 256-bit root master key for `oms-ext-embodied`, zeroized on drop and redacted in `Debug`.
#[derive(Clone)]
pub struct EmbodiedMasterKey(Zeroizing<[u8; 32]>);

impl fmt::Debug for EmbodiedMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmbodiedMasterKey([REDACTED])")
    }
}

impl EmbodiedMasterKey {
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

    /// Encodes the key as `om-emk-<base64url>` inside a zeroizing string.
    #[must_use]
    pub fn to_encoded(&self) -> Zeroizing<String> {
        let b64 = URL_SAFE_NO_PAD.encode(*self.0);
        Zeroizing::new(format!("{MASTER_KEY_PREFIX}{b64}"))
    }

    /// Parses `om-emk-<base64url>`, 64-char hex, raw 32-byte binary, or a >=32-byte secret phrase.
    pub fn parse_file_bytes(raw: &[u8], path: &Path) -> Result<Self> {
        if raw.len() == 32 && std::str::from_utf8(raw).is_err() {
            let mut key = [0_u8; 32];
            key.copy_from_slice(raw);
            return Ok(Self::from_bytes(key));
        }

        let text = std::str::from_utf8(raw).map_err(|_| {
            EmbodiedError::Vault(format!(
                "master key file '{}' is neither raw 32-byte key nor UTF-8",
                path.display()
            ))
        })?;
        let trimmed = text.trim();
        if let Some(body) = trimmed.strip_prefix(MASTER_KEY_PREFIX) {
            let mut decoded = URL_SAFE_NO_PAD.decode(body).map_err(|err| {
                EmbodiedError::Vault(format!("invalid master key base64url: {err}"))
            })?;
            if decoded.len() != 32 {
                decoded.zeroize();
                return Err(EmbodiedError::Vault(format!(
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
                    EmbodiedError::Vault("invalid hex character in master key".to_owned())
                })?;
                let lo = hex_nibble(chunk[1]).ok_or_else(|| {
                    EmbodiedError::Vault("invalid hex character in master key".to_owned())
                })?;
                key[i] = (hi << 4) | lo;
            }
            return Ok(Self::from_bytes(key));
        }
        if trimmed.len() >= 32 {
            let digest = Sha256::digest(trimmed.as_bytes());
            let mut key = [0_u8; 32];
            key.copy_from_slice(&digest);
            return Ok(Self::from_bytes(key));
        }

        Err(EmbodiedError::Vault(format!(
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
            return Err(EmbodiedError::Vault(format!(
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
            .map_err(|err| EmbodiedError::Vault(format!("HKDF expansion failed: {err}")))?;
        Ok(out)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct SaltedTokenRecord {
    salt_b64: String,
    hash_b64: String,
    created_at_ms: i64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct VaultPayload {
    cerebellum_secrets: BTreeMap<String, String>,
    body_tokens: BTreeMap<String, SaltedTokenRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    body_secret_envs: BTreeMap<String, BTreeMap<String, String>>,
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        for value in self.cerebellum_secrets.values_mut() {
            value.zeroize();
        }
        for env_map in self.body_secret_envs.values_mut() {
            zeroize_string_map(env_map);
        }
    }
}

fn zeroize_string_map(map: &mut BTreeMap<String, String>) {
    for val in map.values_mut() {
        val.zeroize();
    }
}

/// Isolated `0600` AEAD-encrypted credential & Body token-hash vault (`embodied.vault`).
pub struct EmbodiedVault {
    vault_path: PathBuf,
    master_key: EmbodiedMasterKey,
    data: RwLock<VaultPayload>,
}

impl fmt::Debug for EmbodiedVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("EmbodiedVault")
            .field("vault_path", &self.vault_path)
            .field("cerebellum_secrets_count", &guard.cerebellum_secrets.len())
            .field("body_tokens_count", &guard.body_tokens.len())
            .field("body_secret_envs_count", &guard.body_secret_envs.len())
            .finish_non_exhaustive()
    }
}

impl EmbodiedVault {
    /// Opens or initializes `<layout>/embodied.vault` using `master_key_file` (or auto-generated
    /// `<layout>/master.key` when omitted).
    pub fn open(layout: &EmbodiedLayout, master_key_file: Option<&Path>) -> Result<Self> {
        let (key_path, create_if_missing) = match master_key_file {
            Some(path) => (path.to_path_buf(), false),
            None => (layout.default_master_key_path(), true),
        };
        let master_key = EmbodiedMasterKey::load_or_init(&key_path, create_if_missing)?;
        Self::open_with_key(layout.vault_path(), master_key)
    }

    /// Opens or initializes an AEAD vault at `vault_path` with an explicit [`EmbodiedMasterKey`].
    pub fn open_with_key(vault_path: PathBuf, master_key: EmbodiedMasterKey) -> Result<Self> {
        let payload = if let Some(ciphertext) =
            read_secret_file_checked(&vault_path, MAX_VAULT_FILE_BYTES)?
        {
            decrypt_vault_payload(&master_key, &ciphertext)?
        } else {
            VaultPayload::default()
        };

        Ok(Self {
            vault_path,
            master_key,
            data: RwLock::new(payload),
        })
    }

    /// Stores or rotates the API key for `cerebellum_id` (`0600` atomic persist).
    pub fn set_cerebellum_secret(&self, cerebellum_id: &str, api_key: String) -> Result<()> {
        validate_identifier(cerebellum_id, "cerebellum")?;
        if api_key.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "cerebellum api_key must not be empty".to_owned(),
            ));
        }
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = guard
            .cerebellum_secrets
            .insert(cerebellum_id.to_owned(), api_key);
        if let Err(err) = self.persist_locked(&guard) {
            if let Some(old) = prev {
                guard
                    .cerebellum_secrets
                    .insert(cerebellum_id.to_owned(), old);
            } else {
                guard.cerebellum_secrets.remove(cerebellum_id);
            }
            return Err(err);
        }
        Ok(())
    }

    /// Reads the zeroizing API key for `cerebellum_id` (strictly for outbound driver requests).
    #[must_use]
    pub fn get_cerebellum_secret(&self, cerebellum_id: &str) -> Option<Zeroizing<String>> {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .cerebellum_secrets
            .get(cerebellum_id)
            .map(|s| Zeroizing::new(s.clone()))
    }

    /// Returns `true` if a secret is stored for `cerebellum_id`.
    #[must_use]
    pub fn has_cerebellum_secret(&self, cerebellum_id: &str) -> bool {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.cerebellum_secrets.contains_key(cerebellum_id)
    }

    /// Removes any stored API key for `cerebellum_id`.
    pub fn delete_cerebellum_secret(&self, cerebellum_id: &str) -> Result<bool> {
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(removed) = guard.cerebellum_secrets.remove(cerebellum_id) else {
            return Ok(false);
        };
        if let Err(err) = self.persist_locked(&guard) {
            guard
                .cerebellum_secrets
                .insert(cerebellum_id.to_owned(), removed);
            return Err(err);
        }
        Ok(true)
    }

    /// Mints a fresh 256-bit Bearer token for `body_id`, persists strictly its salted SHA-256 hash,
    /// and returns the plaintext token once inside a zeroizing string.
    pub fn create_body_token(&self, body_id: &str) -> Result<Zeroizing<String>> {
        validate_identifier(body_id, "body")?;
        let mut secret_bytes = Zeroizing::new([0_u8; 32]);
        let mut salt_bytes = [0_u8; 16];
        rand::rng().fill_bytes(secret_bytes.as_mut());
        rand::rng().fill_bytes(&mut salt_bytes);

        let plaintext = Zeroizing::new(format!(
            "{BODY_TOKEN_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(*secret_bytes)
        ));
        let digest = compute_salted_token_hash(&salt_bytes, plaintext.as_bytes());
        let record = SaltedTokenRecord {
            salt_b64: URL_SAFE_NO_PAD.encode(salt_bytes),
            hash_b64: URL_SAFE_NO_PAD.encode(digest),
            created_at_ms: unix_now_ms(),
        };

        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = guard.body_tokens.insert(body_id.to_owned(), record);
        if let Err(err) = self.persist_locked(&guard) {
            if let Some(old) = prev {
                guard.body_tokens.insert(body_id.to_owned(), old);
            } else {
                guard.body_tokens.remove(body_id);
            }
            return Err(err);
        }
        Ok(plaintext)
    }

    /// Authenticates an incoming Reverse-WS Bearer token in constant time and returns the bound
    /// `body_id` if valid.
    #[must_use]
    pub fn authenticate_body_token(&self, presented_token: &str) -> Option<String> {
        let presented = presented_token.trim();
        if !presented.starts_with(BODY_TOKEN_PREFIX) {
            return None;
        }
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut matched_body: Option<String> = None;
        for (body_id, record) in &guard.body_tokens {
            let Ok(salt) = URL_SAFE_NO_PAD.decode(&record.salt_b64) else {
                continue;
            };
            let Ok(expected) = URL_SAFE_NO_PAD.decode(&record.hash_b64) else {
                continue;
            };
            let actual = compute_salted_token_hash(&salt, presented.as_bytes());
            if constant_time_eq(&actual, &expected) {
                matched_body = Some(body_id.clone());
            }
        }
        matched_body
    }

    /// Returns `true` if a Reverse-WS Bearer token hash exists for `body_id`.
    #[must_use]
    pub fn has_body_token(&self, body_id: &str) -> bool {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.body_tokens.contains_key(body_id)
    }

    /// Revokes the active Bearer token for `body_id`, returning `true` if one existed.
    pub fn revoke_body_token(&self, body_id: &str) -> Result<bool> {
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(removed) = guard.body_tokens.remove(body_id) else {
            return Ok(false);
        };
        if let Err(err) = self.persist_locked(&guard) {
            guard.body_tokens.insert(body_id.to_owned(), removed);
            return Err(err);
        }
        Ok(true)
    }

    /// Replaces the `stdio` secret environment variable map for `body_id` (`0600` atomic persist).
    /// Passing an empty map deletes any stored secret env entries for `body_id`.
    pub fn set_body_secret_env(
        &self,
        body_id: &str,
        mut env: BTreeMap<String, String>,
    ) -> Result<()> {
        validate_identifier(body_id, "body")?;
        if let Err(err) = validate_env_map(&env) {
            zeroize_string_map(&mut env);
            return Err(err);
        }
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = if env.is_empty() {
            guard.body_secret_envs.remove(body_id)
        } else {
            guard.body_secret_envs.insert(body_id.to_owned(), env)
        };
        if let Err(err) = self.persist_locked(&guard) {
            if let Some(old) = prev {
                if let Some(mut failed) = guard.body_secret_envs.insert(body_id.to_owned(), old) {
                    zeroize_string_map(&mut failed);
                }
            } else if let Some(mut failed) = guard.body_secret_envs.remove(body_id) {
                zeroize_string_map(&mut failed);
            }
            return Err(err);
        }
        if let Some(mut old) = prev {
            zeroize_string_map(&mut old);
        }
        Ok(())
    }

    /// Partially updates the `stdio` secret environment map for `body_id`, removing `unset_keys`,
    /// upserting `upsert` entries while preserving untouched sibling keys, or clearing all when
    /// `clear_all == true`. Returns `true` if the stored secrets changed.
    pub fn patch_body_secret_env(
        &self,
        body_id: &str,
        upsert: Option<&BTreeMap<String, String>>,
        unset_keys: &[String],
        clear_all: bool,
    ) -> Result<bool> {
        validate_identifier(body_id, "body")?;
        validate_secret_env_update(upsert, unset_keys, clear_all)?;
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = guard.body_secret_envs.get(body_id).cloned();
        let mut next = if clear_all {
            BTreeMap::new()
        } else {
            prev.clone().unwrap_or_default()
        };
        for key in unset_keys {
            if let Some(mut removed) = next.remove(key) {
                removed.zeroize();
            }
        }
        if let Some(map) = upsert {
            for (k, v) in map {
                if let Some(mut replaced) = next.insert(k.clone(), v.clone()) {
                    replaced.zeroize();
                }
            }
        }
        let unchanged = match &prev {
            Some(existing) => existing == &next,
            None => next.is_empty(),
        };
        if unchanged {
            zeroize_string_map(&mut next);
            if let Some(mut prev_copy) = prev {
                zeroize_string_map(&mut prev_copy);
            }
            return Ok(false);
        }
        if next.is_empty() {
            if let Some(mut removed_live) = guard.body_secret_envs.remove(body_id) {
                zeroize_string_map(&mut removed_live);
            }
        } else if let Some(mut replaced_live) =
            guard.body_secret_envs.insert(body_id.to_owned(), next)
        {
            zeroize_string_map(&mut replaced_live);
        }
        if let Err(err) = self.persist_locked(&guard) {
            if let Some(old) = prev {
                if let Some(mut failed) = guard.body_secret_envs.insert(body_id.to_owned(), old) {
                    zeroize_string_map(&mut failed);
                }
            } else if let Some(mut failed) = guard.body_secret_envs.remove(body_id) {
                zeroize_string_map(&mut failed);
            }
            return Err(err);
        }
        if let Some(mut old) = prev {
            zeroize_string_map(&mut old);
        }
        Ok(true)
    }

    /// Reads the zeroizing `stdio` secret environment map for `body_id` (strictly for spawning the
    /// managed child process or snapshotting before a fallible `StateStore` write).
    #[must_use]
    pub fn get_body_secret_env(&self, body_id: &str) -> BTreeMap<String, Zeroizing<String>> {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .body_secret_envs
            .get(body_id)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), Zeroizing::new(v.clone())))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Restores a previously snapshotted `stdio` secret environment map (used to roll back Vault
    /// changes when a paired `StateStore` write fails).
    pub fn restore_body_secret_env(
        &self,
        body_id: &str,
        snapshot: &BTreeMap<String, Zeroizing<String>>,
    ) -> Result<()> {
        let plain: BTreeMap<String, String> = snapshot
            .iter()
            .map(|(k, v)| (k.clone(), (**v).clone()))
            .collect();
        self.set_body_secret_env(body_id, plain)
    }

    /// Returns sorted secret environment variable key names configured for `body_id` (values redacted).
    #[must_use]
    pub fn body_secret_env_keys(&self, body_id: &str) -> Vec<String> {
        let guard = self
            .data
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .body_secret_envs
            .get(body_id)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Deletes all stored `stdio` secret environment variables for `body_id`, returning `true` if any existed.
    pub fn delete_body_secret_env(&self, body_id: &str) -> Result<bool> {
        let mut guard = self
            .data
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(mut removed) = guard.body_secret_envs.remove(body_id) else {
            return Ok(false);
        };
        if let Err(err) = self.persist_locked(&guard) {
            guard.body_secret_envs.insert(body_id.to_owned(), removed);
            return Err(err);
        }
        zeroize_string_map(&mut removed);
        Ok(true)
    }

    fn persist_locked(&self, payload: &VaultPayload) -> Result<()> {
        let ciphertext = encrypt_vault_payload(&self.master_key, payload)?;
        write_file_atomic_0600(&self.vault_path, &ciphertext)
    }
}

fn compute_salted_token_hash(salt: &[u8], token: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"omachine:embodied:body-token:v1:");
    hasher.update(salt);
    hasher.update(b":");
    hasher.update(token);
    hasher.finalize().into()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn encrypt_vault_payload(
    master_key: &EmbodiedMasterKey,
    payload: &VaultPayload,
) -> Result<Vec<u8>> {
    let subkey = master_key.derive_subkey(HKDF_INFO_VAULT)?;
    let cipher = XChaCha20Poly1305::new((&*subkey).into());
    let mut nonce_bytes = [0_u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from(nonce_bytes);

    let plaintext = Zeroizing::new(
        serde_json::to_vec(payload)
            .map_err(|err| EmbodiedError::Vault(format!("serialize vault failed: {err}")))?,
    );
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: VAULT_AAD,
            },
        )
        .map_err(|_| EmbodiedError::Vault("AEAD vault encryption failed".to_owned()))?;

    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn decrypt_vault_payload(master_key: &EmbodiedMasterKey, raw: &[u8]) -> Result<VaultPayload> {
    if raw.len() < HEADER_LEN || &raw[..VAULT_MAGIC.len()] != VAULT_MAGIC {
        return Err(EmbodiedError::Vault(
            "corrupted or unsupported embodied.vault header".to_owned(),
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
                EmbodiedError::Vault(
                    "failed to decrypt embodied.vault (wrong master key or tampered file)"
                        .to_owned(),
                )
            })?,
    );
    serde_json::from_slice(&plaintext)
        .map_err(|err| EmbodiedError::Vault(format!("invalid vault JSON payload: {err}")))
}

fn read_secret_file_checked(path: &Path, max_bytes: u64) -> Result<Option<Zeroizing<Vec<u8>>>> {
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
        Err(err) => return Err(EmbodiedError::Io(err)),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(EmbodiedError::Vault(format!(
            "secret path '{}' is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o007 != 0 {
            return Err(EmbodiedError::Vault(format!(
                "secret file '{}' has world-accessible permissions {:04o}; expected 0600 or 0400/0440",
                path.display(),
                mode
            )));
        }
    }
    if meta.len() > max_bytes {
        return Err(EmbodiedError::Vault(format!(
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

fn write_file_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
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
