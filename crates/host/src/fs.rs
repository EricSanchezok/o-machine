// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Crash-safe atomic filesystem helpers (`temp -> write -> sync_all -> rename`), POSIX
//! `0700`/`0600` permission guards, and lexical path normalization shared by O-Machine executables.

use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeroize::Zeroizing;

use crate::error::{HostError, Result};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates `dir` (and any missing parents) and enforces `0700` permissions on Unix.
pub fn ensure_secure_dir(dir: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file, `fsync`, and `rename`.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_impl(path, bytes, None)
}

/// Atomically writes sensitive `bytes` to `path` with strict `0600` Unix permissions from creation.
pub fn write_secret_0600_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_impl(path, bytes, Some(0o600))
}

/// Atomically creates a brand-new `0600` secret file at `path`, refusing to overwrite any existing
/// file or follow a symlink at the final path component.
pub fn write_secret_0600_create_new(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        ensure_secure_dir(parent)?;
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!(
                "refusing to overwrite existing secret file '{}'",
                path.display()
            ),
        )));
    }

    let tmp = unique_temp_sibling(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        drop(file);

        // `hard_link` is atomic and fails with `AlreadyExists` without following symlinks at `path`.
        match fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(err) if err.kind() == ErrorKind::Unsupported => {
                let _ = fs::remove_file(&tmp);
                let mut direct = OpenOptions::new();
                direct.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    direct.mode(0o600);
                }
                let mut dst = direct.open(path)?;
                dst.write_all(bytes)?;
                dst.sync_all()?;
                Ok(())
            }
            Err(err) => Err(err),
        }
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(HostError::Io(err));
    }
    Ok(())
}

/// Atomically writes an executable binary to `path` with strict `0700` Unix permissions before rename.
pub fn write_executable_0700_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_impl(path, bytes, Some(0o700))
}

/// Atomically writes pretty-printed JSON (with trailing newline) to `path`.
pub fn write_json_atomic<T: serde::Serialize>(path: &Path, val: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(val)
        .map_err(|err| HostError::Serialization(format!("serialize json failed: {err}")))?;
    bytes.push(b'\n');
    write_bytes_atomic(path, &bytes)
}

/// Fails fast on Unix if `path` exposes group or other permission bits (`mode & 0o077 != 0`).
pub fn verify_secret_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta = fs::metadata(path)?;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o077) != 0 {
            return Err(HostError::InsecurePermissions {
                path: path.to_path_buf(),
                mode,
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Fails fast if `path` is not a regular file or, on Unix, has world bits or group write/exec bits
/// set (`mode & 0o037 != 0`), while allowing owner-only (`0400`/`0600`) and group-read-only
/// (`0440`/`0640`, common for Docker Secrets and Kubernetes `fsGroup` mounts). Returns `Ok(true)`
/// when group-read permission (`0o040`) is set so callers can emit an informational note.
pub fn verify_secret_file_not_world_readable(path: &Path) -> Result<bool> {
    let meta = fs::metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::InvalidInput,
            format!("secret file '{}' is not a regular file", path.display()),
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if (mode & 0o037) != 0 {
            return Err(HostError::InsecurePermissions {
                path: path.to_path_buf(),
                mode,
            });
        }
        Ok((mode & 0o040) != 0)
    }
    #[cfg(not(unix))]
    {
        Ok(false)
    }
}

/// Reads and validates a single-line bearer token from `path` into a [`Zeroizing<String>`],
/// enforcing regular-file type, non-world-readable / non-group-writable permissions
/// (`0400`/`0600`/`0440`/`0640`), a strict `max_bytes` ceiling (without silent truncation),
/// non-empty content, and absence of control characters.
///
/// Returns `(trimmed_token, group_readable)`.
pub fn read_secret_token_file(path: &Path, max_bytes: u64) -> Result<(Zeroizing<String>, bool)> {
    let group_readable = verify_secret_file_not_world_readable(path)?;
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::InvalidInput,
            format!(
                "secret token path '{}' is not a regular file",
                path.display()
            ),
        )));
    }
    if meta.len() > max_bytes {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "secret token file '{}' exceeds {max_bytes} bytes",
                path.display()
            ),
        )));
    }
    let mut raw = Zeroizing::new(String::new());
    file.take(max_bytes.saturating_add(1))
        .read_to_string(&mut raw)?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "secret token file '{}' exceeds {max_bytes} bytes",
                path.display()
            ),
        )));
    }
    let trimmed = Zeroizing::new(raw.trim().to_owned());
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(HostError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "secret token file '{}' is empty or contains control characters",
                path.display()
            ),
        )));
    }
    Ok((trimmed, group_readable))
}

/// Lexically normalizes `.` and `..` components without requiring `path` to exist on disk.
#[must_use]
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn write_atomic_impl(path: &Path, bytes: &[u8], unix_mode: Option<u32>) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        if unix_mode.is_some() {
            if !parent.exists() {
                ensure_secure_dir(parent)?;
            }
        } else {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = unique_temp_sibling(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = unix_mode {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(mode);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        if let Some(mode) = unix_mode {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(HostError::Io(err));
    }
    Ok(())
}

fn unique_temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tmpfile");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u32(std::process::id());
    h1.write_u64(seq);
    h1.write_u128(nanos);
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(h1.finish());
    h2.write(name.as_bytes());
    path.with_file_name(format!(
        ".{name}.tmp.{:016x}{:016x}",
        h1.finish(),
        h2.finish()
    ))
}
