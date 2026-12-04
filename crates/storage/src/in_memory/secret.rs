// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-RAM reference [`SecretStore`] zeroizing stored credentials on overwrite, deletion, or drop.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::RwLock;

use async_trait::async_trait;
use kernel::store::{SecretStore, is_valid_secret_key};
use kernel::{KernelError, Result};
use proto::permissions::is_valid_extension_id;
use zeroize::Zeroizing;

use crate::in_memory::{read_lock, write_lock};

/// Pure-RAM namespace-isolated [`SecretStore`] with redacted `Debug` and zeroization on drop.
#[derive(Default)]
pub struct InMemorySecretStore {
    namespaces: RwLock<BTreeMap<String, BTreeMap<String, Zeroizing<String>>>>,
}

impl InMemorySecretStore {
    /// Creates an empty [`InMemorySecretStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for InMemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = read_lock(&self.namespaces).len();
        f.debug_struct("InMemorySecretStore")
            .field("namespaces", &count)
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
        write_lock(&self.namespaces)
            .entry(namespace.to_owned())
            .or_default()
            .insert(key.to_owned(), Zeroizing::new(value));
        Ok(())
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
