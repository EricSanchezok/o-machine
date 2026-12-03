// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Zero-dependency FIPS 180-4 SHA-256 bearer-token hashing, constant-time digest verification,
//! and `StateStore`-backed hot-reloadable `TokenStore`.

use std::fmt::Write as _;
use std::sync::RwLock;

use proto::{SourceId, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{KernelError, Result};
use crate::store::StateStore;

/// `StateStore` key prefix storing hashed [`PersistedTokenRecord`] entries (`kernel:auth:token:<id>`).
pub(super) const TOKEN_STATE_PREFIX: &str = "kernel:auth:token:";

/// Per-token authorization policy binding a bearer secret to a specific `SourceId` and plane set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPolicy {
    /// Authenticated `SourceId` bound to this token.
    pub source_id: SourceId,
    /// Grants access to the conversational Data Plane (`Send`, `Sync`, `Cancel`, `Stream`).
    pub allow_data: bool,
    /// Grants access to the administrative and binary Control Plane (`ControlRequest`, blobs).
    pub allow_control: bool,
    /// Grants access to the remote Capability Plane (`Register`, `InvokeProgress`, `InvokeResult`).
    pub allow_capability: bool,
}

impl TokenPolicy {
    /// Grants Data Plane access only for `source_id`.
    pub fn data_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: false,
            allow_capability: false,
        }
    }

    /// Grants Control Plane access only for `source_id`.
    pub fn control_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: false,
            allow_control: true,
            allow_capability: false,
        }
    }

    /// Grants Capability Plane access only for `source_id`.
    pub fn capability_only(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: false,
            allow_control: false,
            allow_capability: true,
        }
    }

    /// Grants Data, Control, and Capability Plane access for `source_id`.
    pub fn full(source_id: SourceId) -> Self {
        Self {
            source_id,
            allow_data: true,
            allow_control: true,
            allow_capability: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTokenRecord {
    id: String,
    sha256_hex: String,
    policy: TokenPolicy,
}

#[derive(Clone)]
struct TokenRecord {
    id: String,
    digest: [u8; 32],
    policy: TokenPolicy,
    persisted: bool,
}

/// Thread-safe bearer-token directory storing only 32-byte SHA-256 digests and verifying
/// incoming tokens in constant time per record without exposing plaintext secrets in RAM.
#[derive(Default)]
pub(super) struct TokenStore {
    records: RwLock<Vec<TokenRecord>>,
}

impl std::fmt::Debug for TokenStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("TokenStore")
            .field("token_count", &count)
            .finish_non_exhaustive()
    }
}

impl TokenStore {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn set_bootstrap_token(&self, raw_token: &str, policy: TokenPolicy) -> Result<()> {
        if raw_token.is_empty() {
            return Err(KernelError::InvalidArgument(
                "bearer 'token' must not be empty".to_owned(),
            ));
        }
        let digest = sha256_digest(raw_token.as_bytes());
        let id = format!("mem:{}", hex_encode(&digest[..8]));
        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(conflict) = records
            .iter()
            .find(|rec| rec.persisted && ct_eq_32(&rec.digest, &digest))
        {
            return Err(KernelError::InvalidArgument(format!(
                "bootstrap token secret is already assigned to persisted token '{}'",
                conflict.id
            )));
        }
        if let Some(existing) = records
            .iter_mut()
            .find(|rec| !rec.persisted && (ct_eq_32(&rec.digest, &digest) || rec.id == id))
        {
            existing.digest = digest;
            existing.policy = policy;
        } else {
            records.push(TokenRecord {
                id,
                digest,
                policy,
                persisted: false,
            });
        }
        Ok(())
    }

    pub(super) fn revoke_bootstrap_token(&self, raw_token: &str) -> bool {
        if raw_token.is_empty() {
            return false;
        }
        let digest = sha256_digest(raw_token.as_bytes());
        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = records.len();
        records.retain(|rec| rec.persisted || !ct_eq_32(&rec.digest, &digest));
        records.len() < before
    }

    pub(super) fn authenticate(&self, raw_token: &str) -> Result<TokenPolicy> {
        let candidate = sha256_digest(raw_token.as_bytes());
        let records = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut matched: Option<TokenPolicy> = None;
        for rec in records.iter() {
            if ct_eq_32(&candidate, &rec.digest) {
                matched = Some(rec.policy.clone());
            }
        }

        if raw_token.is_empty() {
            return Err(KernelError::Unauthorized("missing bearer token".to_owned()));
        }
        matched.ok_or_else(|| KernelError::Unauthorized("invalid bearer token".to_owned()))
    }

    pub(super) async fn put_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
        digest: [u8; 32],
        policy: TokenPolicy,
    ) -> Result<()> {
        validate_token_id(id)?;
        {
            let records = self
                .records
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(conflict) = records
                .iter()
                .find(|rec| rec.persisted && rec.id != id && ct_eq_32(&rec.digest, &digest))
            {
                return Err(KernelError::InvalidArgument(format!(
                    "bearer token secret is already assigned to persisted token '{}'",
                    conflict.id
                )));
            }
        }

        let record = PersistedTokenRecord {
            id: id.to_owned(),
            sha256_hex: hex_encode(&digest),
            policy: policy.clone(),
        };
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.set_typed(&key, &record).await?;

        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Replace any previous record for `id` and drop any bootstrap shadow sharing `digest`.
        records.retain(|rec| rec.id != id && (rec.persisted || !ct_eq_32(&rec.digest, &digest)));
        records.push(TokenRecord {
            id: id.to_owned(),
            digest,
            policy,
            persisted: true,
        });
        Ok(())
    }

    pub(super) async fn revoke_persisted_token(
        &self,
        state: &dyn StateStore,
        id: &str,
    ) -> Result<bool> {
        validate_token_id(id)?;
        let key = format!("{TOKEN_STATE_PREFIX}{id}");
        state.delete(&key).await?;

        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = records.len();
        records.retain(|rec| rec.id != id);
        Ok(records.len() < before)
    }

    pub(super) async fn reload_from_state(&self, state: &dyn StateStore) -> Result<usize> {
        let rows = state.scan(TOKEN_STATE_PREFIX, 1024).await?;
        let mut loaded = Vec::with_capacity(rows.len());
        for (_key, val) in rows {
            let parsed: PersistedTokenRecord =
                serde_json::from_value(val).map_err(|err| KernelError::Store {
                    kind: crate::error::StoreErrorKind::Serialization,
                    message: format!("corrupt persisted token record: {err}"),
                })?;
            let digest = parse_sha256_hex(&parsed.sha256_hex)?;
            loaded.push(TokenRecord {
                id: parsed.id,
                digest,
                policy: parsed.policy,
                persisted: true,
            });
        }

        let count = loaded.len();
        let mut records = self
            .records
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        records.retain(|rec| !rec.persisted);
        for item in loaded {
            records.retain(|rec| !ct_eq_32(&rec.digest, &item.digest));
            records.push(item);
        }
        Ok(count)
    }

    pub(super) fn list_metadata(&self) -> Vec<Value> {
        let mut list: Vec<TokenRecord> = self
            .records
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.into_iter()
            .map(|rec| {
                json!({
                    "id": rec.id,
                    "persisted": rec.persisted,
                    "policy": rec.policy,
                })
            })
            .collect()
    }
}

fn validate_token_id(id: &str) -> Result<()> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed != id || id.starts_with("mem:") {
        return Err(KernelError::InvalidArgument(
            "token 'id' must be non-empty, trimmed, and must not start with reserved 'mem:'"
                .to_owned(),
        ));
    }
    Ok(())
}

#[inline]
pub(super) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= std::hint::black_box(a[i] ^ b[i]);
    }
    std::hint::black_box(diff) == 0
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(super) fn parse_sha256_hex(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(KernelError::InvalidArgument(
            "sha256_hex must be exactly 64 ASCII hex characters".to_owned(),
        ));
    }
    let mut out = [0_u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let slice = &hex[idx * 2..idx * 2 + 2];
        *slot = u8::from_str_radix(slice, 16).map_err(|_| {
            KernelError::InvalidArgument(
                "sha256_hex contains non-hexadecimal characters".to_owned(),
            )
        })?;
    }
    Ok(out)
}

const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

// Source: NIST FIPS PUB 180-4 (Secure Hash Standard, Section 6.2 SHA-256)
// Derived: pure safe-Rust compression implementation avoiding transitive crypto crate bloat.
pub(super) fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_H0;
    let bit_len = (data.len() as u64).wrapping_mul(8);

    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() + 8) % 64 != 0 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        compress_sha256_block(&mut state, chunk);
    }

    let mut out = [0_u8; 32];
    for (idx, word) in state.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn compress_sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0_u32; 64];
    for (idx, slot) in schedule.iter_mut().take(16).enumerate() {
        let base = idx * 4;
        *slot = u32::from_be_bytes([
            block[base],
            block[base + 1],
            block[base + 2],
            block[base + 3],
        ]);
    }
    for idx in 16..64 {
        let s0 = schedule[idx - 15].rotate_right(7)
            ^ schedule[idx - 15].rotate_right(18)
            ^ (schedule[idx - 15] >> 3);
        let s1 = schedule[idx - 2].rotate_right(17)
            ^ schedule[idx - 2].rotate_right(19)
            ^ (schedule[idx - 2] >> 10);
        schedule[idx] = schedule[idx - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[idx - 7])
            .wrapping_add(s1);
    }

    let [
        mut reg_a,
        mut reg_b,
        mut reg_c,
        mut reg_d,
        mut reg_e,
        mut reg_f,
        mut reg_g,
        mut reg_h,
    ] = *state;
    for idx in 0..64 {
        let sum1 = reg_e.rotate_right(6) ^ reg_e.rotate_right(11) ^ reg_e.rotate_right(25);
        let ch = (reg_e & reg_f) ^ ((!reg_e) & reg_g);
        let temp1 = reg_h
            .wrapping_add(sum1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[idx])
            .wrapping_add(schedule[idx]);
        let sum0 = reg_a.rotate_right(2) ^ reg_a.rotate_right(13) ^ reg_a.rotate_right(22);
        let maj = (reg_a & reg_b) ^ (reg_a & reg_c) ^ (reg_b & reg_c);
        let temp2 = sum0.wrapping_add(maj);

        reg_h = reg_g;
        reg_g = reg_f;
        reg_f = reg_e;
        reg_e = reg_d.wrapping_add(temp1);
        reg_d = reg_c;
        reg_c = reg_b;
        reg_b = reg_a;
        reg_a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(reg_a);
    state[1] = state[1].wrapping_add(reg_b);
    state[2] = state[2].wrapping_add(reg_c);
    state[3] = state[3].wrapping_add(reg_d);
    state[4] = state[4].wrapping_add(reg_e);
    state[5] = state[5].wrapping_add(reg_f);
    state[6] = state[6].wrapping_add(reg_g);
    state[7] = state[7].wrapping_add(reg_h);
}
