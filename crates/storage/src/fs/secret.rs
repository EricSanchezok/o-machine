// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local `0700`/`0600` filesystem [`SecretStore`] implementation ([`FsSecretStore`]) isolating
//! extension credentials outside SQLite WAL/backup archives with deterministic namespace wiping.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use kernel::store::{SecretStore, is_valid_secret_key};
use kernel::{KernelError, Result, StoreErrorKind};
use proto::permissions::is_valid_extension_id;
use tempfile::NamedTempFile;
use tokio::sync::Mutex;
use zeroize::Zeroize as _;

use super::{ensure_dir_0700, io_err, sync_dir_best_effort};

/// Filesystem-backed `0600` per-namespace credential vault (`<root>/<namespace>.json`).
#[derive(Clone)]
pub struct FsSecretStore {
    root: PathBuf,
    locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
}

impl std::fmt::Debug for FsSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsSecretStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl FsSecretStore {
    /// Opens or initializes `<root>` with strict `0700` Unix permissions.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        ensure_dir_0700(&root)?;
        Ok(Self {
            root,
            locks: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Root directory storing per-namespace `0600` secret JSON files.
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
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
        self.root.join(format!("{namespace}.json"))
    }
}

#[async_trait]
impl SecretStore for FsSecretStore {
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<String>> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        let key_owned = key.to_owned();
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&path)?;
            let out = map.remove(&key_owned);
            zeroize_map(&mut map);
            Ok(out)
        })
        .await
    }

    async fn set(&self, namespace: &str, key: &str, mut value: String) -> Result<()> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let root = self.root.clone();
        let path = self.file_path(namespace);
        let key_owned = key.to_owned();
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&path)?;
            if let Some(mut old) = map.insert(key_owned, std::mem::take(&mut value)) {
                old.zeroize();
            }
            let write_res = write_namespace_map(&root, &path, &map);
            zeroize_map(&mut map);
            write_res
        })
        .await
    }

    async fn delete(&self, namespace: &str, key: &str) -> Result<bool> {
        validate_ns_and_key(namespace, key)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let root = self.root.clone();
        let path = self.file_path(namespace);
        let key_owned = key.to_owned();
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&path)?;
            let removed = if let Some(mut old) = map.remove(&key_owned) {
                old.zeroize();
                true
            } else {
                false
            };
            let res = if !removed {
                Ok(false)
            } else if map.is_empty() {
                remove_file_if_exists(&path)?;
                Ok(true)
            } else {
                write_namespace_map(&root, &path, &map)?;
                Ok(true)
            };
            zeroize_map(&mut map);
            res
        })
        .await
    }

    async fn list_keys(&self, namespace: &str) -> Result<Vec<String>> {
        validate_ns(namespace)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        spawn_blocking_store(move || {
            let mut map = read_namespace_map(&path)?;
            let keys: Vec<String> = map.keys().cloned().collect();
            zeroize_map(&mut map);
            Ok(keys)
        })
        .await
    }

    async fn clear_namespace(&self, namespace: &str) -> Result<usize> {
        validate_ns(namespace)?;
        let lock = self.namespace_lock(namespace);
        let _guard = lock.lock().await;
        let path = self.file_path(namespace);
        let ns_owned = namespace.to_owned();
        let count = spawn_blocking_store(move || {
            let count = match read_namespace_map(&path) {
                Ok(mut map) => {
                    let len = map.len();
                    zeroize_map(&mut map);
                    len
                }
                Err(err) => {
                    tracing::warn!(
                        namespace = %ns_owned,
                        path = %path.display(),
                        error = %err,
                        "clearing corrupt or mis-permissioned secret namespace file best-effort"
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
    if !is_valid_extension_id(namespace) {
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

fn read_namespace_map(path: &Path) -> Result<BTreeMap<String, String>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    verify_file_mode_0600(path)?;
    let mut raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => {
            return Err(io_err(
                &format!("read secret file '{}'", path.display()),
                &err,
            ));
        }
    };
    let parsed = serde_json::from_str::<BTreeMap<String, String>>(&raw).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("corrupt secret file '{}': {err}", path.display()),
        )
    });
    raw.zeroize();
    parsed
}

fn write_namespace_map(root: &Path, path: &Path, map: &BTreeMap<String, String>) -> Result<()> {
    ensure_dir_0700(root)?;
    let mut serialized = serde_json::to_vec_pretty(map).map_err(|err| {
        KernelError::store(
            StoreErrorKind::Serialization,
            format!("serialize secret file failed: {err}"),
        )
    })?;
    serialized.push(b'\n');

    let mut tmp =
        NamedTempFile::new_in(root).map_err(|err| io_err("create secret staging file", &err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))
            .map_err(|err| io_err("chmod 0600 secret staging file", &err))?;
    }
    let write_res = tmp
        .as_file_mut()
        .write_all(&serialized)
        .and_then(|()| tmp.as_file().sync_all());
    serialized.zeroize();
    write_res.map_err(|err| io_err("write secret staging file", &err))?;

    tmp.persist(path).map_err(|err| {
        io_err(
            &format!("persist secret file '{}'", path.display()),
            &err.error,
        )
    })?;
    sync_dir_best_effort(root);
    Ok(())
}

fn verify_file_mode_0600(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path)
            .map_err(|err| io_err(&format!("stat secret file '{}'", path.display()), &err))?
            .permissions()
            .mode()
            & 0o777;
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
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(
            &format!("remove secret file '{}'", path.display()),
            &err,
        )),
    }
}

fn zeroize_map(map: &mut BTreeMap<String, String>) {
    for val in map.values_mut() {
        val.zeroize();
    }
}
