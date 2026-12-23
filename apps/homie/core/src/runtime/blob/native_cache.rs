// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Disposable, verified copies for a native viewer. The filesystem lock
//! covers verification, publication and pruning, never a network wait.

use proto::{BlobId, DEFAULT_MAX_BLOB_UPLOAD_BYTES};
use sha2::{Digest as _, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
    time::SystemTime,
};
use tempfile::NamedTempFile;

const MAX_BLOB_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_BLOB_CACHE_BUCKETS: usize = 200;

pub(super) struct NativeCache<'a> {
    root: &'a Path,
    _lock: File,
}

impl<'a> NativeCache<'a> {
    pub(super) fn lock(root: &'a Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".maintenance.lock"))?;
        file.lock()?;
        Ok(Self { root, _lock: file })
    }

    /// A digest may occur with several different display names. Budget each
    /// copy separately so one bucket cannot grow beyond the file limit.
    pub(super) fn file_path(root: &Path, id: &BlobId, filename: &str) -> PathBuf {
        let key = Sha256::new()
            .chain_update(id.as_str())
            .chain_update([0])
            .chain_update(filename)
            .finalize();
        let address = BlobId::from_sha256(key.into());
        root.join(address.as_str().trim_start_matches("sha256:"))
            .join(filename)
    }

    pub(super) fn verified_hit(&self, path: &Path, id: &BlobId, size: u64) -> io::Result<bool> {
        let bucket = self.bucket(path)?;
        if !fs::symlink_metadata(bucket).is_ok_and(|meta| meta.is_dir())
            || !verified_file(path, id, size)
        {
            return Ok(false);
        }
        // An external viewer may already hold the verified file read-only.
        let _ = File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(SystemTime::now()));
        Ok(true)
    }

    pub(super) fn publish(&self, file: NamedTempFile, path: &Path) -> io::Result<()> {
        let bucket = self.bucket(path)?;
        match fs::create_dir(bucket) {
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(bucket)?.is_dir() => {}
            result => result?,
        }
        file.persist(path).map_err(|err| err.error)?;
        prune(
            self.root,
            MAX_BLOB_CACHE_BYTES,
            MAX_BLOB_CACHE_BUCKETS,
            Some(bucket),
        );
        Ok(())
    }

    fn bucket<'b>(&self, path: &'b Path) -> io::Result<&'b Path> {
        path.parent()
            .filter(|dir| dir.parent() == Some(self.root))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    }
}

/// Prune least recently used complete native copies under both quota limits.
pub fn prune_blob_cache_dir(cache_root: &Path, max_bytes: u64, max_buckets: usize) {
    if cache_root.is_dir()
        && let Ok(_cache) = NativeCache::lock(cache_root)
    {
        prune(cache_root, max_bytes, max_buckets, None);
    }
}

fn prune(cache_root: &Path, max_bytes: u64, max_buckets: usize, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    let mut buckets: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Some((size, modified)) = measure_cache_bucket(&path) else {
            continue;
        };
        total_bytes = total_bytes.saturating_add(size);
        buckets.push((path, size, modified));
    }

    if total_bytes <= max_bytes && buckets.len() <= max_buckets {
        return;
    }

    buckets.sort_by_key(|(_, _, modified)| *modified);
    let mut remaining = buckets.len();
    for (path, size, _) in buckets {
        if total_bytes <= max_bytes && remaining <= max_buckets {
            break;
        }
        if Some(path.as_path()) != keep && std::fs::remove_dir_all(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(size);
            remaining = remaining.saturating_sub(1);
        }
    }
}

fn measure_cache_bucket(bucket: &Path) -> Option<(u64, SystemTime)> {
    let mut total: u64 = 0;
    let mut newest = std::fs::metadata(bucket)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let entries = std::fs::read_dir(bucket).ok()?;
    for entry in entries {
        let entry = entry.ok()?;
        // Older builds stage inside the bucket. A sibling process may still be writing.
        if let Some(name) = entry.file_name().to_str()
            && name.starts_with(".homie-")
            && Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("part"))
        {
            return None;
        }
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
            if meta.file_type().is_file() {
                total = total.saturating_add(meta.len());
            }
            if let Ok(mtime) = meta.modified()
                && mtime > newest
            {
                newest = mtime;
            }
        }
    }
    Some((total, newest))
}

fn verified_file(path: &Path, expected: &BlobId, length: u64) -> bool {
    if length > DEFAULT_MAX_BLOB_UPLOAD_BYTES as u64
        || !std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() == length)
    {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = file.take(length + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return BlobId::from_sha256(hash.finalize().into()) == *expected,
            Ok(bytes) => hash.update(&buffer[..bytes]),
            Err(_) => return false,
        }
    }
}
