// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Encrypted, descriptor-hardened local filesystem [`SecretStore`] ([`FsSecretStore`]) isolating
//! extension credentials outside SQLite WAL/backup archives in `0700`/`0600` per-namespace
//! `XChaCha20-Poly1305` vaults (`<root>/<namespace>.vault`) with HKDF-SHA256 key separation,
//! atomic `compare_and_set`, quota enforcement, and deterministic namespace wiping.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use kernel::store::{SecretStore, is_valid_secret_key};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::permissions::is_valid_secret_namespace;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use super::io_err;
use super::secret_crypto::{
    SecretMasterKey, decrypt_namespace_map, encrypt_namespace_map, ensure_secret_dir_secure,
    read_secret_file_nofollow, write_secret_file_atomic_0600,
};
use crate::secret::{SecretStoreQuota, constant_time_opt_eq};

/// Encrypted `0600` per-namespace credential vault (`<root>/<namespace>.vault`).
#[derive(Clone)]
pub struct FsSecretStore {
    root: PathBuf,
    master_key: SecretMasterKey,
    quota: SecretStoreQuota,
    locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
}

impl std::fmt::Debug for FsSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsSecretStore")
            .field("root", &self.root)
            .field("quota", &self.quota)
            .finish_non_exhaustive()
    }
}

impl FsSecretStore {
    /// Opens or initializes `<root>` with owner-only permissions (`0700` Unix / protected DACL
    /// Windows) and [`SecretStoreQuota::default()`].
    pub fn open(root: impl Into<PathBuf>, master_key: SecretMasterKey) -> Result<Self> {
        Self::open_with_quota(root, master_key, SecretStoreQuota::default())
    }

    /// Opens or initializes `<root>` with an explicit [`SecretStoreQuota`].
    pub fn open_with_quota(
        root: impl Into<PathBuf>,
        master_key: SecretMasterKey,
        quota: SecretStoreQuota,
    ) -> Result<Self> {
        let root = root.into();
        ensure_secret_dir_secure(&root)?;
        Ok(Self {
            root,
            master_key,
            quota,
            locks: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Root directory storing encrypted per-namespace `.vault` files.
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Active per-namespace capacity limits.
    #[inline]
    #[must_use]
    pub const fn quota(&self) -> SecretStoreQuota {
        self.quota
    }

    fn namespace_lock(&self, namespace: &str) -> Arc<Mutex<()>> {
        if let Some(lock) = self
            .locks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(namespace)
        {
            return Arc::clone(lock);
        }
        let mut guard = self
            .locks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            guard
                .entry(namespace.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn file_path(&self, namespace: &str) -> PathBuf {
        self.root.join(format!("{namespace}.vault"))
    }
}

#[async_trait]
impl SecretStore for FsSecretStore {
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let key_owned = key.to_owned();
        let master = self.master_key.clone();
        let max_file = self.quota.max_vault_file_bytes();
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&master, &ns_owned, &path, max_file)?;
            Ok(map.remove(&key_owned).map(|v| v.as_str().to_owned()))
        })
        .await
    }

    async fn set(&self, namespace: &str, key: &str, value: String) -> Result<()> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let root = self.root.clone();
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let key_owned = key.to_owned();
        let master = self.master_key.clone();
        let quota = self.quota;
        let val = Zeroizing::new(value);
        spawn_blocking_store(move || {
            let mut map =
                read_namespace_map(&master, &ns_owned, &path, quota.max_vault_file_bytes())?;
            check_map_quota(quota, &ns_owned, &key_owned, &val, &map)?;
            map.insert(key_owned, val);
            write_namespace_map(&master, &ns_owned, &root, &path, &map)
        })
        .await
    }

    async fn compare_and_set(
        &self,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        next: Option<String>,
    ) -> Result<bool> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let root = self.root.clone();
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let key_owned = key.to_owned();
        let expected_owned = expected.map(|s| Zeroizing::new(s.to_owned()));
        let next_owned = next.map(Zeroizing::new);
        let master = self.master_key.clone();
        let quota = self.quota;
        spawn_blocking_store(move || {
            let mut map =
                read_namespace_map(&master, &ns_owned, &path, quota.max_vault_file_bytes())?;
            let current = map.get(&key_owned).map(|v| v.as_str());
            let exp_ref = expected_owned.as_deref().map(String::as_str);
            if !constant_time_opt_eq(current, exp_ref) {
                return Ok(false);
            }
            if let Some(val) = next_owned {
                check_map_quota(quota, &ns_owned, &key_owned, &val, &map)?;
                map.insert(key_owned, val);
                write_namespace_map(&master, &ns_owned, &root, &path, &map)?;
            } else if map.remove(&key_owned).is_some() {
                if map.is_empty() {
                    remove_file_if_exists(&path)?;
                } else {
                    write_namespace_map(&master, &ns_owned, &root, &path, &map)?;
                }
            }
            Ok(true)
        })
        .await
    }

    async fn delete(&self, namespace: &str, key: &str) -> Result<bool> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let root = self.root.clone();
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let key_owned = key.to_owned();
        let master = self.master_key.clone();
        let max_file = self.quota.max_vault_file_bytes();
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&master, &ns_owned, &path, max_file)?;
            let removed = map.remove(&key_owned).is_some();
            if !removed {
                Ok(false)
            } else if map.is_empty() {
                remove_file_if_exists(&path)?;
                Ok(true)
            } else {
                write_namespace_map(&master, &ns_owned, &root, &path, &map)?;
                Ok(true)
            }
        })
        .await
    }

    async fn list_keys(&self, namespace: &str) -> Result<Vec<String>> {
        validate_ns(namespace)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let master = self.master_key.clone();
        let max_file = self.quota.max_vault_file_bytes();
        spawn_blocking_store(move || {
            let map = read_namespace_map(&master, &ns_owned, &path, max_file)?;
            Ok(map.keys().cloned().collect())
        })
        .await
    }

    async fn clear_namespace(&self, namespace: &str) -> Result<usize> {
        validate_ns(namespace)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let master = self.master_key.clone();
        let max_file = self.quota.max_vault_file_bytes();
        let count = spawn_blocking_store(move || {
            let count = match read_namespace_map(&master, &ns_owned, &path, max_file) {
                Ok(map) => map.len(),
                Err(err) => {
                    tracing::warn!(
                        namespace = %ns_owned,
                        path = %path.display(),
                        error = %err,
                        "clearing corrupt or mis-permissioned secret vault file best-effort"
                    );
                    0
                }
            };
            remove_file_if_exists(&path)?;
            Ok(count)
        })
        .await?;
        {
            let mut guard = self
                .locks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.get(namespace).is_some_and(|existing| {
                Arc::ptr_eq(existing, &lock) && Arc::strong_count(existing) == 2
            }) {
                guard.remove(namespace);
            }
        }
        Ok(count)
    }
}

async fn spawn_blocking_store<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|err| {
        KernelError::store(
            StoreErrorKind::Internal,
            format!("secret store task panicked: {err}"),
        )
    })?
}

fn validate_ns(namespace: &str) -> Result<()> {
    if !is_valid_secret_namespace(namespace) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret namespace '{namespace}'"
        )));
    }
    Ok(())
}

fn validate_ns_and_key(namespace: &str, key: &str) -> Result<()> {
    validate_ns(namespace)?;
    if !is_valid_secret_key(key) {
        return Err(KernelError::InvalidArgument(format!(
            "invalid secret key '{key}'"
        )));
    }
    Ok(())
}

fn check_map_quota(
    quota: SecretStoreQuota,
    namespace: &str,
    key: &str,
    value: &str,
    map: &BTreeMap<String, Zeroizing<String>>,
) -> Result<()> {
    let total_bytes: usize = map
        .iter()
        .map(|(k, v)| k.len().saturating_add(v.len()))
        .sum();
    let existing_len = map.get(key).map(|v| v.len());
    quota.check_upsert(namespace, key, value, map.len(), existing_len, total_bytes)
}

fn read_namespace_map(
    master: &SecretMasterKey,
    namespace: &str,
    path: &Path,
    max_file_bytes: u64,
) -> Result<BTreeMap<String, Zeroizing<String>>> {
    let Some(raw) = read_secret_file_nofollow(path, max_file_bytes)? else {
        return Ok(BTreeMap::new());
    };
    decrypt_namespace_map(master, namespace, &raw, path)
}

fn write_namespace_map(
    master: &SecretMasterKey,
    namespace: &str,
    root: &Path,
    path: &Path,
    map: &BTreeMap<String, Zeroizing<String>>,
) -> Result<()> {
    let ciphertext = encrypt_namespace_map(master, namespace, map)?;
    write_secret_file_atomic_0600(root, path, &ciphertext)
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(
            &format!("remove secret vault '{}'", path.display()),
            &err,
        )),
    }
}
