// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability-confined workspace filesystem boundary powered by Bytecode Alliance `cap-std`.
//!
//! Defeats path traversal (`..`), absolute paths, Windows drive/UNC/reserved device names,
//! TOCTOU symlink escapes, and FIFO/device-file open deadlocks (`fstatat` before `open`).

use std::io::Read as _;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use cap_std::fs::{Dir, Metadata, OpenOptions};
use proto::skill::{SKILL_ENTRY_FILE, is_valid_skill_file_path};
use rand::RngExt as _;

use crate::contract::{Result, WorkspaceError};

const IGNORED_SKILL_ENTRIES: &[&str] = &[".git", ".DS_Store", "Thumbs.db"];

/// One regular file collected securely through `cap-std` for skill installation.
#[derive(Debug, Clone)]
pub struct CollectedWorkspaceFile {
    /// Normalized `POSIX` relative path inside the skill root (e.g. `"SKILL.md"`).
    pub path: String,
    /// Raw file bytes.
    pub bytes: Vec<u8>,
    /// Whether Unix executable bits (`0o111`) were set on the source file.
    pub executable: bool,
}

/// Windows reserved DOS device names rejected on every platform for portable workspace paths.
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Capability-confined handle to a single mounted workspace directory.
pub struct WorkspaceDir {
    dir: Dir,
    canonical_root: PathBuf,
}

impl std::fmt::Debug for WorkspaceDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceDir")
            .field("canonical_root", &self.canonical_root)
            .finish_non_exhaustive()
    }
}

impl WorkspaceDir {
    /// Opens (creating if missing) and canonicalizes `root` as a `cap-std` capability directory.
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root).map_err(|err| {
            WorkspaceError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "failed to create workspace directory '{}': {err}",
                    root.display()
                ),
            ))
        })?;
        let canonical_root = root.canonicalize().map_err(|err| {
            WorkspaceError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "failed to canonicalize workspace directory '{}': {err}",
                    root.display()
                ),
            ))
        })?;
        if !canonical_root.is_dir() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "workspace root '{}' is not a directory",
                canonical_root.display()
            )));
        }
        let dir = Dir::open_ambient_dir(&canonical_root, cap_std::ambient_authority()).map_err(
            |err| {
                WorkspaceError::Io(std::io::Error::new(
                    err.kind(),
                    format!(
                        "failed to open capability handle for workspace '{}': {err}",
                        canonical_root.display()
                    ),
                ))
            },
        )?;
        Ok(Self {
            dir,
            canonical_root,
        })
    }

    /// Returns the canonical absolute host path of this workspace root.
    #[inline]
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Resolves an optional relative `cwd` strictly inside this workspace, verifying that the
    /// target exists, is a directory, and does not escape via symlinks.
    pub fn resolve_cwd(&self, raw_cwd: Option<&str>) -> Result<PathBuf> {
        let Some(raw) = raw_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(self.canonical_root.clone());
        };
        let clean = sanitize_relative_path(raw, true)?;
        if clean.as_os_str().is_empty() {
            return Ok(self.canonical_root.clone());
        }

        let meta = self.dir.metadata(&clean).map_err(|err| {
            map_cap_err(
                &err,
                raw,
                "working directory does not exist or escapes workspace",
            )
        })?;
        if !meta.is_dir() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "working directory '{raw}' is not a directory"
            )));
        }

        let resolved = self
            .canonical_root
            .join(&clean)
            .canonicalize()
            .map_err(|err| {
                WorkspaceError::PathViolation(format!(
                    "failed to resolve working directory '{raw}' inside workspace: {err}"
                ))
            })?;
        if !resolved.starts_with(&self.canonical_root) {
            return Err(WorkspaceError::PathViolation(format!(
                "working directory '{raw}' escapes workspace boundary via symlink"
            )));
        }
        Ok(resolved)
    }

    /// Reads a confined regular file inside this workspace with FIFO/device/symlink protection
    /// and an optional byte ceiling (`0` = unlimited).
    ///
    /// Uses `cap-std` `metadata()` (`fstatat`) **before** `open()` so named pipes (`mkfifo`)
    /// are rejected immediately without blocking the worker task on `open(O_RDONLY)`.
    pub fn read_regular_file(&self, raw_path: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let clean = sanitize_relative_path(raw_path, false)?;

        let pre_meta = self
            .dir
            .metadata(&clean)
            .map_err(|err| map_cap_err(&err, raw_path, "cannot access workspace file"))?;
        if !pre_meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "workspace path '{raw_path}' is not a regular file (directories, FIFOs, sockets, and devices are rejected)"
            )));
        }
        if max_bytes > 0 && pre_meta.len() > max_bytes {
            return Err(WorkspaceError::LimitExceeded(format!(
                "workspace file '{raw_path}' ({} bytes) exceeds max_blob_transfer_bytes ({max_bytes} bytes)",
                pre_meta.len()
            )));
        }

        let mut file = self
            .dir
            .open(&clean)
            .map_err(|err| map_cap_err(&err, raw_path, "cannot open workspace file"))?;

        let post_meta = file.metadata()?;
        if !post_meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "workspace path '{raw_path}' changed to a non-regular file"
            )));
        }

        let mut buf = Vec::new();
        if max_bytes > 0 {
            let cap = max_bytes.saturating_add(1);
            std::io::Read::by_ref(&mut file)
                .take(cap)
                .read_to_end(&mut buf)?;
            if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
                return Err(WorkspaceError::LimitExceeded(format!(
                    "workspace file '{raw_path}' grew beyond max_blob_transfer_bytes ({max_bytes} bytes)"
                )));
            }
        } else {
            file.read_to_end(&mut buf)?;
        }
        Ok(buf)
    }

    /// Atomically writes `bytes` to `raw_path` inside this workspace (`temp -> sync_all -> rename`)
    /// through `cap-std`, creating missing parent directories inside the workspace boundary.
    pub fn write_file_atomic(
        &self,
        raw_path: &str,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<PathBuf> {
        let clean = sanitize_relative_path(raw_path, false)?;

        if let Ok(existing) = self.dir.symlink_metadata(&clean) {
            if existing.is_dir() {
                return Err(WorkspaceError::PathViolation(format!(
                    "destination '{raw_path}' is an existing directory"
                )));
            }
            if !overwrite {
                return Err(WorkspaceError::PathViolation(format!(
                    "destination '{raw_path}' already exists (pass overwrite=true to replace)"
                )));
            }
        }

        let parent = clean.parent().unwrap_or_else(|| Path::new(""));
        if !parent.as_os_str().is_empty() {
            self.dir.create_dir_all(parent).map_err(|err| {
                map_cap_err(&err, raw_path, "cannot create workspace parent directory")
            })?;
        }

        let tmp_name = format!(".om-blob-{:016x}.tmp", rand::rng().random::<u64>());
        let tmp_rel = if parent.as_os_str().is_empty() {
            PathBuf::from(&tmp_name)
        } else {
            parent.join(&tmp_name)
        };

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        let mut tmp_file = self
            .dir
            .open_with(&tmp_rel, &opts)
            .map_err(|err| map_cap_err(&err, raw_path, "cannot create staging file"))?;

        let write_result = (|| -> std::io::Result<()> {
            tmp_file.write_all(bytes)?;
            tmp_file.sync_all()?;
            Ok(())
        })();
        drop(tmp_file);

        if let Err(err) = write_result {
            let _ = self.dir.remove_file(&tmp_rel);
            return Err(WorkspaceError::Io(err));
        }

        if let Err(err) = self.dir.rename(&tmp_rel, &self.dir, &clean) {
            let _ = self.dir.remove_file(&tmp_rel);
            return Err(map_cap_err(
                &err,
                raw_path,
                "cannot commit downloaded file into workspace",
            ));
        }

        Ok(clean)
    }

    /// Walks a confined workspace directory (or single regular file) strictly via `cap-std`
    /// directory handles, rejecting symlinks/FIFOs/devices/traversals and skipping `.git` /
    /// `.DS_Store` / `Thumbs.db`.
    pub fn collect_skill_tree(
        &self,
        raw_path: &str,
        max_files: usize,
        max_total_bytes: u64,
    ) -> Result<Vec<CollectedWorkspaceFile>> {
        let clean = sanitize_relative_path(raw_path, true)?;
        let meta = if clean.as_os_str().is_empty() {
            self.dir.dir_metadata().map_err(|err| {
                map_cap_err(&err, raw_path, "cannot stat workspace root directory")
            })?
        } else {
            self.dir
                .symlink_metadata(&clean)
                .map_err(|err| map_cap_err(&err, raw_path, "cannot inspect skill path"))?
        };
        if meta.file_type().is_symlink() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill path '{raw_path}' must not be a symlink"
            )));
        }
        if meta.is_file() {
            let bytes = self.read_regular_file(raw_path, max_total_bytes)?;
            return Ok(vec![CollectedWorkspaceFile {
                path: SKILL_ENTRY_FILE.to_owned(),
                bytes,
                executable: false,
            }]);
        }
        if !meta.is_dir() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill path '{raw_path}' must be a directory or regular file"
            )));
        }

        let start_dir = if clean.as_os_str().is_empty() {
            self.dir.try_clone()?
        } else {
            self.dir
                .open_dir(&clean)
                .map_err(|err| map_cap_err(&err, raw_path, "cannot open skill directory"))?
        };
        let mut out = Vec::new();
        let mut total_bytes = 0_u64;
        walk_cap_skill_dir(
            &start_dir,
            "",
            max_files,
            max_total_bytes,
            &mut out,
            &mut total_bytes,
        )?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

fn walk_cap_skill_dir(
    dir: &Dir,
    prefix: &str,
    max_files: usize,
    max_total_bytes: u64,
    out: &mut Vec<CollectedWorkspaceFile>,
    total_bytes: &mut u64,
) -> Result<()> {
    let entries = dir.entries()?;
    for entry in entries {
        let entry = entry?;
        let os_name = entry.file_name();
        let Some(name_str) = os_name.to_str() else {
            return Err(WorkspaceError::PathViolation(
                "skill directory contains a non-UTF-8 entry name".to_owned(),
            ));
        };
        if IGNORED_SKILL_ENTRIES.contains(&name_str) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let meta = dir
            .symlink_metadata(&os_name)
            .map_err(|err| map_cap_err(&err, &rel, "cannot stat skill entry"))?;
        if meta.file_type().is_symlink() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill entry '{rel}' must not be a symlink"
            )));
        }
        if meta.is_dir() {
            let sub = dir
                .open_dir(&os_name)
                .map_err(|err| map_cap_err(&err, &rel, "cannot open skill subdirectory"))?;
            walk_cap_skill_dir(&sub, &rel, max_files, max_total_bytes, out, total_bytes)?;
            continue;
        }
        if !meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill entry '{rel}' is not a regular file"
            )));
        }
        if !is_valid_skill_file_path(&rel) {
            return Err(WorkspaceError::InvalidArgument(format!(
                "invalid skill file path '{rel}'"
            )));
        }
        if out.len() >= max_files {
            return Err(WorkspaceError::LimitExceeded(format!(
                "skill directory exceeds maximum of {max_files} files"
            )));
        }
        let remaining = max_total_bytes.saturating_sub(*total_bytes);
        if meta.len() > remaining {
            return Err(WorkspaceError::LimitExceeded(format!(
                "skill total size exceeds maximum of {max_total_bytes} bytes"
            )));
        }
        let mut file = dir
            .open(&os_name)
            .map_err(|err| map_cap_err(&err, &rel, "cannot open skill file"))?;
        let post_meta = file.metadata()?;
        if !post_meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill entry '{rel}' changed to a non-regular file"
            )));
        }
        let mut bytes = Vec::new();
        std::io::Read::by_ref(&mut file)
            .take(remaining.saturating_add(1))
            .read_to_end(&mut bytes)?;
        let actual_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        *total_bytes = total_bytes.saturating_add(actual_len);
        if *total_bytes > max_total_bytes {
            return Err(WorkspaceError::LimitExceeded(format!(
                "skill total size exceeds maximum of {max_total_bytes} bytes"
            )));
        }
        out.push(CollectedWorkspaceFile {
            path: rel,
            bytes,
            executable: is_cap_executable(&post_meta),
        });
    }
    Ok(())
}

fn is_cap_executable(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt as _;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// Validates and normalizes a workspace-relative path string.
///
/// When `allow_root_dot` is `true`, `"."` resolves to an empty `PathBuf` (representing the root).
/// Rejects NUL bytes, leading `/` or `\`, Windows drive prefixes (`C:...`), UNC paths, `..`
/// traversal components, and Windows reserved device names (`CON`, `NUL`, `PRN`, `COM1`, etc.).
pub fn sanitize_relative_path(raw: &str, allow_root_dot: bool) -> Result<PathBuf> {
    if raw.is_empty() {
        return Err(WorkspaceError::InvalidArgument(
            "workspace path must not be empty".to_owned(),
        ));
    }
    if raw.bytes().any(|b| b == 0) {
        return Err(WorkspaceError::PathViolation(
            "workspace path must not contain NUL bytes".to_owned(),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(WorkspaceError::PathViolation(format!(
            "workspace path '{raw}' must be relative"
        )));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(WorkspaceError::PathViolation(format!(
            "workspace path '{raw}' must not include a drive prefix"
        )));
    }

    let normalized_slashes = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized_slashes).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let seg_str = seg.to_string_lossy();
                if is_windows_reserved_component(&seg_str) {
                    return Err(WorkspaceError::PathViolation(format!(
                        "workspace path '{raw}' uses reserved device name '{seg_str}'"
                    )));
                }
                clean.push(seg);
            }
            Component::ParentDir => {
                return Err(WorkspaceError::PathViolation(format!(
                    "workspace path '{raw}' escapes workspace boundary via '..'"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(WorkspaceError::PathViolation(format!(
                    "workspace path '{raw}' must be relative"
                )));
            }
        }
    }

    if clean.as_os_str().is_empty() && !allow_root_dot {
        return Err(WorkspaceError::InvalidArgument(format!(
            "workspace file path '{raw}' must reference a file, not the workspace root"
        )));
    }
    Ok(clean)
}

fn is_windows_reserved_component(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches(['.', ' ']);
    let stem = trimmed.split('.').next().unwrap_or("");
    let lower = stem.to_ascii_lowercase();
    WINDOWS_RESERVED_NAMES.contains(&lower.as_str())
}

fn map_cap_err(err: &std::io::Error, raw_path: &str, context: &str) -> WorkspaceError {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            WorkspaceError::NotFound(format!("{context}: '{raw_path}' ({err})"))
        }
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput => {
            WorkspaceError::PathViolation(format!("{context}: '{raw_path}' ({err})"))
        }
        _ => WorkspaceError::Io(std::io::Error::new(
            err.kind(),
            format!("{context}: '{raw_path}' ({err})"),
        )),
    }
}
