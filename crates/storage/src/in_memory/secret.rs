// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM reference [`SecretStore`] zeroizing stored credentials on overwrite, deletion, or drop,
//! enforcing identical [`SecretStoreQuota`] limits and atomic `compare_and_set` semantics as
//! `FsSecretStore`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::RwLock;

use async_trait::async_trait;
use kernel::store::{SecretStore, is_valid_secret_key};
use kernel::{KernelError, Result};
use proto::permissions::is_valid_extension_id;
use zeroize::Zeroizing;

use crate::in_memory::{read_lock, write_lock};
use crate::secret::{SecretStoreQuota, constant_time_opt_eq};

/// Pure-RAM namespace-isolated [`SecretStore`] with redacted `Debug` and zeroization on drop.
pub struct InMemorySecretStore {
    namespaces: RwLock<BTreeMap<String, BTreeMap<String, Zeroizing<String>>>>,
    quota: SecretStoreQuota,
}

impl Default for InMemorySecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySecretStore {
    /// Creates an empty [`InMemorySecretStore`] with [`SecretStoreQuota::default()`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_quota(SecretStoreQuota::default())
    }

    /// Creates an empty [`InMemorySecretStore`] enforcing an explicit [`SecretStoreQuota`].
    #[must_use]
    pub fn with_quota(quota: SecretStoreQuota) -> Self {
        Self {
            namespaces: RwLock::new(BTreeMap::new()),
            quota,
        }
    }
}

impl fmt::Debug for InMemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = read_lock(&self.namespaces).len();
        f.debug_struct("InMemorySecretStore")
            .field("namespaces", &count)
            .field("quota", &self.quota)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl SecretStore for InMemorySecretStore {
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        validate_ns_and_key(namespace, key)?;
        Ok(read_lock(&self.namespaces)
            .get(namespace)
            .and_then(|ns| ns.get(key))
            .map(|val| val.as_str().to_owned()))
    }

    async fn set(&self, namespace: &str, key: &str, value: String) -> Result<()> {
        validate_ns_and_key(namespace, key)?;
        let mut guard = write_lock(&self.namespaces);
        let ns_map = guard.entry(namespace.to_owned()).or_default();
        check_in_memory_quota(self.quota, namespace, key, &value, ns_map)?;
        ns_map.insert(key.to_owned(), Zeroizing::new(value));
        Ok(())
    }

    async fn compare_and_set(
        &self,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        next: Option<String>,
    ) -> Result<bool> {
        validate_ns_and_key(namespace, key)?;
        let mut guard = write_lock(&self.namespaces);
        let current = guard
            .get(namespace)
            .and_then(|ns| ns.get(key))
            .map(|val| val.as_str());
        if !constant_time_opt_eq(current, expected) {
            return Ok(false);
        }
        match next {
            Some(value) => {
                let ns_map = guard.entry(namespace.to_owned()).or_default();
                check_in_memory_quota(self.quota, namespace, key, &value, ns_map)?;
                ns_map.insert(key.to_owned(), Zeroizing::new(value));
            }
            None => {
                if let Some(ns_map) = guard.get_mut(namespace) {
                    ns_map.remove(key);
                    if ns_map.is_empty() {
                        guard.remove(namespace);
                    }
                }
            }
        }
        Ok(true)
    }

    async fn delete(&self, namespace: &str, key: &str) -> Result<bool> {
        validate_ns_and_key(namespace, key)?;
        let mut guard = write_lock(&self.namespaces);
        let removed = guard
            .get_mut(namespace)
            .is_some_and(|ns| ns.remove(key).is_some());
        if guard.get(namespace).is_some_and(BTreeMap::is_empty) {
            guard.remove(namespace);
        }
        Ok(removed)
    }

    async fn list_keys(&self, namespace: &str) -> Result<Vec<String>> {
        if !is_valid_extension_id(namespace) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid secret namespace '{namespace}'"
            )));
        }
        Ok(read_lock(&self.namespaces)
            .get(namespace)
            .map(|ns| ns.keys().cloned().collect())
            .unwrap_or_default())
    }

    async fn clear_namespace(&self, namespace: &str) -> Result<usize> {
        if !is_valid_extension_id(namespace) {
            return Err(KernelError::InvalidArgument(format!(
                "invalid secret namespace '{namespace}'"
            )));
        }
        Ok(write_lock(&self.namespaces)
            .remove(namespace)
            .map_or(0, |ns| ns.len()))
    }
}

fn check_in_memory_quota(
    quota: SecretStoreQuota,
    namespace: &str,
    key: &str,
    value: &str,
    ns_map: &BTreeMap<String, Zeroizing<String>>,
) -> Result<()> {
    let total_bytes: usize = ns_map
        .iter()
        .map(|(k, v)| k.len().saturating_add(v.len()))
        .sum();
    let existing_len = ns_map.get(key).map(|v| v.len());
    quota.check_upsert(
        namespace,
        key,
        value,
        ns_map.len(),
        existing_len,
        total_bytes,
    )
}

fn validate_ns_and_key(namespace: &str, key: &str) -> Result<()> {
    if !is_valid_extension_id(namespace) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret namespace '{namespace}'"
        )));
    }
    if !is_valid_secret_key(key) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret key '{key}'"
        )));
    }
    Ok(())
}
