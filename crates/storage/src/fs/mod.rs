// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure content-addressed local filesystem blob store ([`FsBlobCas`]):
//! - Two-level SHA-256 directory sharding (`<root>/<ab>/<cd>/<hex>`) preventing directory degradation
//! - Same-mount `.tmp/` staging with [`tempfile::NamedTempFile::persist_noclobber`] (`0600` +
//!   `sync_all` + parent dir `sync_all`), eliminating `EXDEV` and partial-write corruption
//! - True bounded-RAM range reads via `seek + take` (never loading multi-MiB blobs into RAM)
//! - Zero dependency on SQLite, reusable across `sqlite + fs`, `postgres + fs`, or custom indexes.

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use kernel::{KernelError, Result, StoreErrorKind};
use proto::{BlobId, Bytes};
use tempfile::NamedTempFile;

use crate::digest::BLOB_ID_PREFIX;

const TMP_DIR_NAME: &str = ".tmp";

/// Content-addressed local disk payload store rooted at a dedicated `blobs/` directory.
#[derive(Debug, Clone)]
pub struct FsBlobCas {
    root: PathBuf,
    tmp_dir: PathBuf,
}

impl FsBlobCas {
    /// Opens or initializes `<root>` and `<root>/.tmp` with strict `0700` Unix permissions and
    /// sweeps any orphaned temporary staging files left behind by a prior unclean crash.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let tmp_dir = root.join(TMP_DIR_NAME);
        ensure_dir_0700(&root)?;
        ensure_dir_0700(&tmp_dir)?;
        sweep_tmp_dir(&tmp_dir)?;
        Ok(Self { root, tmp_dir })
    }

    /// Root directory hosting sharded blob payload files.
    #[inline]
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// Resolves the canonical sharded path `<root>/<hex[0..2]>/<hex[2..4]>/<hex>` for a valid
    /// `sha256:<64-lowercase-hex>` [`BlobId`].
    pub fn blob_path(&self, id: &BlobId) -> Result<PathBuf> {
        let hex = extract_valid_sha256_hex(id)?;
        Ok(self.root.join(&hex[0..2]).join(&hex[2..4]).join(hex))
    }

    /// Returns `true` when the payload file for `id` currently exists on disk.
    pub fn exists_sync(&self, id: &BlobId) -> Result<bool> {
        Ok(self.blob_path(id)?.is_file())
    }

    /// Synchronously writes `bytes` to `id`'s sharded path if absent using same-mount `0600`
    /// [`NamedTempFile`] staging, `sync_all`, and atomic `persist_noclobber`.
    pub fn write_if_absent_sync(&self, id: &BlobId, bytes: &[u8]) -> Result<()> {
        let target = self.blob_path(id)?;
        if target.is_file() {
            return Ok(());
        }
        let parent = target.parent().ok_or_else(|| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("blob path '{}' missing parent directory", target.display()),
            )
        })?;
        ensure_dir_0700(parent)?;

        let mut tmp = NamedTempFile::new_in(&self.tmp_dir)
            .map_err(|err| io_err("create blob staging file", &err))?;
        tmp.as_file_mut()
            .write_all(bytes)
            .map_err(|err| io_err("write blob staging file", &err))?;
        tmp.as_file()
            .sync_all()
            .map_err(|err| io_err("sync blob staging file", &err))?;

        match tmp.persist_noclobber(&target) {
            Ok(_) => {
                sync_dir_best_effort(parent);
                Ok(())
            }
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                // Content-addressed payload is immutable: a concurrent writer persisted the
                // exact same SHA-256 bytes first; `tmp` auto-deletes on drop.
                Ok(())
            }
            Err(err) => Err(io_err(
                &format!("persist blob '{}'", target.display()),
                &err.error,
            )),
        }
    }

    /// Async wrapper over [`Self::write_if_absent_sync`] executed on Tokio's blocking pool.
    pub async fn write_if_absent(&self, id: BlobId, bytes: Bytes) -> Result<()> {
        let cas = self.clone();
        tokio::task::spawn_blocking(move || cas.write_if_absent_sync(&id, &bytes))
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("blob write task panicked: {err}"),
                )
            })?
    }

    /// Synchronously reads the full payload bytes for `id`.
    pub fn read_all_sync(&self, id: &BlobId) -> Result<Bytes> {
        let path = self.blob_path(id)?;
        match fs::read(&path) {
            Ok(data) => Ok(Bytes::from(data)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Err(KernelError::BlobNotFound(id.clone()))
            }
            Err(err) => Err(io_err(&format!("read blob '{}'", path.display()), &err)),
        }
    }

    /// Async wrapper over [`Self::read_all_sync`] executed on Tokio's blocking pool.
    pub async fn read_all(&self, id: BlobId) -> Result<Bytes> {
        let cas = self.clone();
        tokio::task::spawn_blocking(move || cas.read_all_sync(&id))
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("blob read task panicked: {err}"),
                )
            })?
    }

    /// Synchronously reads up to `limit` bytes starting at `offset` via `seek + take`,
    /// never loading bytes outside the requested window into RAM.
    pub fn read_range_sync(&self, id: &BlobId, offset: u64, limit: usize) -> Result<Bytes> {
        let path = self.blob_path(id)?;
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(KernelError::BlobNotFound(id.clone()));
            }
            Err(err) => return Err(io_err(&format!("open blob '{}'", path.display()), &err)),
        };

        let total = file
            .metadata()
            .map_err(|err| io_err("stat blob file", &err))?
            .len();
        if limit == 0 || offset >= total {
            return Ok(Bytes::new());
        }

        let remaining = total.saturating_sub(offset);
        let to_read = usize::try_from(remaining).map_or(limit, |rem| rem.min(limit));
        file.seek(SeekFrom::Start(offset))
            .map_err(|err| io_err("seek blob file", &err))?;

        let mut buf = Vec::with_capacity(to_read);
        file.take(u64::try_from(to_read).unwrap_or(u64::MAX))
            .read_to_end(&mut buf)
            .map_err(|err| io_err("read blob range", &err))?;
        Ok(Bytes::from(buf))
    }

    /// Async wrapper over [`Self::read_range_sync`] executed on Tokio's blocking pool.
    pub async fn read_range(&self, id: BlobId, offset: u64, limit: usize) -> Result<Bytes> {
        let cas = self.clone();
        tokio::task::spawn_blocking(move || cas.read_range_sync(&id, offset, limit))
            .await
            .map_err(|err| {
                KernelError::store(
                    StoreErrorKind::Internal,
                    format!("blob range read task panicked: {err}"),
                )
            })?
    }

    /// Removes the payload file for `id` if present (ignoring `NotFound`).
    pub fn remove_if_exists_sync(&self, id: &BlobId) -> Result<()> {
        let path = self.blob_path(id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_err(&format!("remove blob '{}'", path.display()), &err)),
        }
    }
}

fn extract_valid_sha256_hex(id: &BlobId) -> Result<&str> {
    let hex = id.as_str().strip_prefix(BLOB_ID_PREFIX).ok_or_else(|| {
        KernelError::InvalidArgument(format!(
            "blob id '{id}' does not use canonical sha256 prefix"
        ))
    })?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(KernelError::InvalidArgument(format!(
            "blob id '{id}' is not a valid 64-char lowercase sha256 hex digest"
        )));
    }
    Ok(hex)
}

fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)
        .map_err(|err| io_err(&format!("create directory '{}'", dir.display()), &err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(dir)
            .map_err(|err| io_err(&format!("stat directory '{}'", dir.display()), &err))?
            .permissions()
            .mode();
        if (mode & 0o777) != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|err| io_err(&format!("chmod 0700 '{}'", dir.display()), &err))?;
        }
    }
    Ok(())
}

fn sweep_tmp_dir(tmp_dir: &Path) -> Result<()> {
    let entries = fs::read_dir(tmp_dir)
        .map_err(|err| io_err(&format!("read tmp dir '{}'", tmp_dir.display()), &err))?;
    for entry in entries {
        let entry = entry.map_err(|err| io_err("iterate tmp dir", &err))?;
        let path = entry.path();
        if path.is_file() {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn io_err(action: &str, err: &io::Error) -> KernelError {
    KernelError::store(StoreErrorKind::Internal, format!("{action}: {err}"))
}
