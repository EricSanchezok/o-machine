// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared zero-dependency FIPS 180-4 SHA-256 content addressing for all `BlobStore` backends.
//!
//! Every `BlobStore` implementation (`in_memory`, and future `fs` / `s3`) derives canonical
//! [`BlobId`] identifiers through [`content_blob_id`], ensuring identical `"sha256:<64-hex>"`
//! keys across storage engines.

use proto::BlobId;

/// Canonical prefix of content-addressed [`BlobId`] values emitted by [`content_blob_id`].
pub const BLOB_ID_PREFIX: &str = "sha256:";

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

/// Computes the raw 32-byte FIPS 180-4 SHA-256 digest of `bytes` without heap allocation.
// Source: NIST FIPS PUB 180-4 (Secure Hash Standard, Section 6.2 SHA-256) — https://csrc.nist.gov/pubs/fips/180-4/upd1/final
// Derived: zero-allocation streaming block compression over full 64-byte slices plus stack tail padding.
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut state = SHA256_H0;
    let (blocks, remainder) = bytes.as_chunks::<64>();
    for block in blocks {
        compress_block(&mut state, block);
    }

    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut tail = [0_u8; 128];
    let rem_len = remainder.len();
    tail[..rem_len].copy_from_slice(remainder);
    tail[rem_len] = 0x80;

    let final_len = if rem_len + 9 <= 64 { 64 } else { 128 };
    tail[final_len - 8..final_len].copy_from_slice(&bit_len.to_be_bytes());

    let (tail_blocks, _) = tail[..final_len].as_chunks::<64>();
    for block in tail_blocks {
        compress_block(&mut state, block);
    }

    let mut digest = [0_u8; 32];
    for (idx, word) in state.iter().enumerate() {
        digest[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// Computes the lowercase 64-character hexadecimal FIPS 180-4 SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let digest = sha256_bytes(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Computes the canonical content-addressed [`BlobId`] (`"sha256:<64-hex>"`) for `bytes`.
pub fn content_blob_id(bytes: &[u8]) -> BlobId {
    let hex = sha256_hex(bytes);
    let mut raw = String::with_capacity(BLOB_ID_PREFIX.len() + hex.len());
    raw.push_str(BLOB_ID_PREFIX);
    raw.push_str(&hex);
    match BlobId::try_from(raw) {
        Ok(id) => id,
        Err(_) => unreachable!("'sha256:<64-hex>' is guaranteed non-empty"),
    }
}

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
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
