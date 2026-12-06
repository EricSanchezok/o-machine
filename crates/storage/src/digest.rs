// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared SHA-256 content addressing for all `BlobStore` backends.
//!
//! Every `BlobStore` implementation (`in_memory`, and future `fs` / `s3`) derives canonical
//! [`BlobId`] identifiers through [`content_blob_id`], ensuring identical `"sha256:<64-hex>"`
//! keys across storage engines.

use proto::BlobId;
use sha2::{Digest as _, Sha256};

/// Canonical prefix of content-addressed [`BlobId`] values emitted by [`content_blob_id`].
pub const BLOB_ID_PREFIX: &str = "sha256:";

/// Computes the raw 32-byte SHA-256 digest of `bytes` using audited `sha2`.
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Formats a raw 32-byte SHA-256 digest as a 64-character lowercase hexadecimal string.
#[must_use]
pub fn format_sha256_hex(digest: [u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format_sha256_hex(sha256_bytes(bytes))
}

/// Constructs a canonical content-addressed [`BlobId`] (`"sha256:<64-hex>"`) from a raw digest.
#[must_use]
pub fn blob_id_from_sha256_bytes(digest: [u8; 32]) -> BlobId {
    let hex = format_sha256_hex(digest);
    let mut raw = String::with_capacity(BLOB_ID_PREFIX.len() + hex.len());
    raw.push_str(BLOB_ID_PREFIX);
    raw.push_str(&hex);
    match BlobId::try_from(raw) {
        Ok(id) => id,
        Err(_) => unreachable!("'sha256:<64-hex>' is guaranteed non-empty"),
    }
}

/// Computes the canonical content-addressed [`BlobId`] (`"sha256:<64-hex>"`) for `bytes`.
pub fn content_blob_id(bytes: &[u8]) -> BlobId {
    blob_id_from_sha256_bytes(sha256_bytes(bytes))
}
