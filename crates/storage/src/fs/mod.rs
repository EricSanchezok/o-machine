// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local filesystem persistence primitives: content-addressed blob store ([`FsBlobCas`]) and
//! `0700`/`0600` per-namespace credential vault ([`FsSecretStore`]).

mod secret;
mod secret_crypto;

pub use secret::FsSecretStore;
pub use secret_crypto::{MASTER_KEY_PREFIX, SecretMasterKey};

use std::fs::{self, File};
use std::io::{self, BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use kernel::{KernelError, Result, StoreErrorKind};
use proto::{BlobId, Bytes};
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

use crate::digest::{BLOB_ID_PREFIX, blob_id_from_sha256_bytes};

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

    /// Opens a disk-backed incremental streaming staging handle under `<root>/.tmp` enforcing
    /// `max_bytes` while computing the SHA-256 content digest incrementally in `O(1)` RAM.
    pub fn begin_staged_write_sync(&self, max_bytes: u64) -> Result<StagedBlobWrite> {
        let tmp = NamedTempFile::new_in(&self.tmp_dir)
            .map_err(|err| io_err("create blob staging file", &err))?;
        Ok(StagedBlobWrite {
            writer: BufWriter::new(tmp),
            hasher: Sha256::new(),
            size_bytes: 0,
            max_bytes,
        })
    }

    /// Atomically commits a finalized, fsynced [`FinalizedStagedBlob`] into its sharded CAS path
    /// via `persist_noclobber` (no-op if the identical immutable content digest already exists).
    pub fn commit_staged_sync(&self, staged: FinalizedStagedBlob) -> Result<()> {
        let target = self.blob_path(&staged.id)?;
        if target.is_file() {
            // `staged.tmp` auto-deletes on drop.
            return Ok(());
        }
        let parent = target.parent().ok_or_else(|| {
            KernelError::store(
                StoreErrorKind::Internal,
                format!("blob path '{}' missing parent directory", target.display()),
            )
        })?;
        ensure_dir_0700(parent)?;

        match staged.tmp.persist_noclobber(&target) {
            Ok(_) => {
                sync_dir_best_effort(parent);
                Ok(())
            }
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(io_err(
                &format!("persist staged blob '{}'", target.display()),
                &err.error,
            )),
        }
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

/// Incremental disk-backed blob staging writer under `<blobs>/.tmp`.
///
/// Dropping an unfinished [`StagedBlobWrite`] automatically unlinks the temporary file.
pub struct StagedBlobWrite {
    writer: BufWriter<NamedTempFile>,
    hasher: Sha256,
    size_bytes: u64,
    max_bytes: u64,
}

impl std::fmt::Debug for StagedBlobWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedBlobWrite")
            .field("size_bytes", &self.size_bytes)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl StagedBlobWrite {
    /// Streams `chunk` into the buffered temporary file and updates the incremental SHA-256 digest.
    pub fn write_chunk_sync(&mut self, chunk: &[u8]) -> Result<()> {
        let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let next_size = self.size_bytes.checked_add(chunk_len).ok_or_else(|| {
            KernelError::InvalidArgument(format!(
                "blob upload exceeds max size of {} bytes",
                self.max_bytes
            ))
        })?;
        if next_size > self.max_bytes {
            return Err(KernelError::InvalidArgument(format!(
                "blob upload exceeds max size of {} bytes",
                self.max_bytes
            )));
        }
        self.writer
            .write_all(chunk)
            .map_err(|err| io_err("write blob staging chunk", &err))?;
        self.hasher.update(chunk);
        self.size_bytes = next_size;
        Ok(())
    }

    /// Flushes and fsyncs the temporary file off the SQLite writer thread and computes its [`BlobId`].
    pub fn finalize_sync(mut self) -> Result<FinalizedStagedBlob> {
        self.writer
            .flush()
            .map_err(|err| io_err("flush blob staging file", &err))?;
        let tmp = self
            .writer
            .into_inner()
            .map_err(|err| io_err("unwrap blob staging buffer", err.error()))?;
        tmp.as_file()
            .sync_all()
            .map_err(|err| io_err("sync blob staging file", &err))?;
        let digest: [u8; 32] = self.hasher.finalize().into();
        let id = blob_id_from_sha256_bytes(digest);
        Ok(FinalizedStagedBlob {
            tmp,
            id,
            size_bytes: self.size_bytes,
        })
    }
}

/// Fsynced staged temporary blob payload ready for atomic CAS commit via [`FsBlobCas::commit_staged_sync`].
pub struct FinalizedStagedBlob {
    tmp: NamedTempFile,
    id: BlobId,
    size_bytes: u64,
}

impl std::fmt::Debug for FinalizedStagedBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FinalizedStagedBlob")
            .field("id", &self.id)
            .field("size_bytes", &self.size_bytes)
            .finish_non_exhaustive()
    }
}

impl FinalizedStagedBlob {
    /// Content-addressed [`BlobId`] computed over every streamed byte.
    #[inline]
    #[must_use]
    pub const fn id(&self) -> &BlobId {
        &self.id
    }

    /// Total payload length in bytes.
    #[inline]
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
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

pub(super) fn ensure_dir_0700(dir: &Path) -> Result<()> {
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

pub(super) fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub(super) fn io_err(action: &str, err: &io::Error) -> KernelError {
    KernelError::store(StoreErrorKind::Internal, format!("{action}: {err}"))
}
