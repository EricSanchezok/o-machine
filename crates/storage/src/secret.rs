// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared [`SecretStoreQuota`] limits and constant-time secret comparison shared across
//! `in_memory` and `fs` `SecretStore` backends.

use kernel::store::{
    DEFAULT_MAX_SECRET_KEYS_PER_NAMESPACE, DEFAULT_MAX_SECRET_NAMESPACE_BYTES,
    DEFAULT_MAX_SECRET_VALUE_BYTES,
};
#[cfg(any(feature = "in-memory", feature = "fs"))]
use kernel::{KernelError, Result};

/// Capacity limits enforced per extension namespace by [`crate::SecretStore`] implementations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretStoreQuota {
    /// Maximum number of distinct keys allowed inside one namespace.
    pub max_keys_per_namespace: usize,
    /// Maximum UTF-8 byte length of any single secret value.
    pub max_value_bytes: usize,
    /// Maximum aggregate plaintext `key.len() + value.len()` bytes inside one namespace.
    pub max_namespace_bytes: usize,
}

impl Default for SecretStoreQuota {
    fn default() -> Self {
        Self {
            max_keys_per_namespace: DEFAULT_MAX_SECRET_KEYS_PER_NAMESPACE,
            max_value_bytes: DEFAULT_MAX_SECRET_VALUE_BYTES,
            max_namespace_bytes: DEFAULT_MAX_SECRET_NAMESPACE_BYTES,
        }
    }
}

impl SecretStoreQuota {
    /// Validates that inserting or updating `(key, value)` in `namespace` stays within quota.
    #[cfg(any(feature = "in-memory", feature = "fs"))]
    pub(crate) fn check_upsert(
        self,
        namespace: &str,
        key: &str,
        value: &str,
        current_key_count: usize,
        existing_value_len: Option<usize>,
        current_total_bytes: usize,
    ) -> Result<()> {
        if value.len() > self.max_value_bytes {
            return Err(KernelError::InvalidArgument(format!(
                "secret value for '{namespace}/{key}' ({} bytes) exceeds maximum ({} bytes)",
                value.len(),
                self.max_value_bytes
            )));
        }
        let next_key_count = if existing_value_len.is_some() {
            current_key_count
        } else {
            current_key_count.saturating_add(1)
        };
        if next_key_count > self.max_keys_per_namespace {
            return Err(KernelError::InvalidArgument(format!(
                "secret namespace '{namespace}' exceeds maximum key count ({})",
                self.max_keys_per_namespace
            )));
        }
        let prev_entry_bytes = existing_value_len.map_or(0, |vlen| key.len().saturating_add(vlen));
        let next_entry_bytes = key.len().saturating_add(value.len());
        let next_total = current_total_bytes
            .saturating_sub(prev_entry_bytes)
            .saturating_add(next_entry_bytes);
        if next_total > self.max_namespace_bytes {
            return Err(KernelError::InvalidArgument(format!(
                "secret namespace '{namespace}' ({next_total} bytes) exceeds maximum size ({} bytes)",
                self.max_namespace_bytes
            )));
        }
        Ok(())
    }

    /// Maximum encrypted `.vault` file byte length permitted on disk before decryption.
    #[cfg(feature = "fs")]
    #[must_use]
    pub(crate) const fn max_vault_file_bytes(self) -> u64 {
        // Account for JSON escaping/quoting overhead + vault header + 24B nonce + 16B Poly1305 tag.
        (self.max_namespace_bytes as u64)
            .saturating_mul(2)
            .saturating_add(64 * 1024)
    }
}

/// Constant-time byte slice equality check used for `SecretStore::compare_and_set` comparisons.
#[cfg(any(feature = "in-memory", feature = "fs"))]
#[must_use]
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Constant-time comparison for `Option<&str>` expected vs stored secrets.
#[cfg(any(feature = "in-memory", feature = "fs"))]
#[must_use]
pub(crate) fn constant_time_opt_eq(current: Option<&str>, expected: Option<&str>) -> bool {
    match (current, expected) {
        (None, None) => true,
        (Some(a), Some(b)) => constant_time_eq(a.as_bytes(), b.as_bytes()),
        _ => false,
    }
}
