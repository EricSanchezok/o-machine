// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Capability-confined workspace filesystem boundary powered by Bytecode Alliance `cap-std`.
//!
//! Provides:
//! - [`WorkspaceDir`]: single-directory `cap-std` confinement defeating path traversal (`..`),
//!   Windows drive/UNC/reserved device names, TOCTOU symlink escapes, and FIFO/device-file
//!   open deadlocks (`fstatat` before `open`).
//! - [`WorkspaceDirs`]: unified multi-directory confinement (`root + extra_dirs`) powering all 7
//!   workspace path entry points (`exec.cwd`, `pull_blob`, `push_blob`, `fs.list`, `fs.read`,
//!   `fs.export_blob`, `install_skill`) with a single longest-prefix resolver.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use cap_std::fs::{Dir, Metadata, OpenOptions};
use proto::skill::{IGNORED_SKILL_ENTRIES, SKILL_ENTRY_FILE, is_valid_skill_file_path};
use rand::RngExt as _;

use crate::blob_bridge::detect_mime;
use crate::contract::{
    DEFAULT_FS_LIST_LIMIT, MAX_CLIENT_READ_BYTES, MAX_FS_LIST_DEPTH, MAX_FS_LIST_LIMIT, Result,
    WorkspaceError, WorkspaceFsEntry, WorkspaceFsEntryKind,
};

/// Bounded file preview result returned by [`WorkspaceDir::read_file_slice`] and
/// [`WorkspaceDirs::read_file_slice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFileSlice {
    /// Normalized path (workspace-relative POSIX path for primary root, or canonical path for `extra_dirs`).
    pub path: String,
    /// Detected MIME type.
    pub mime: String,
    /// Total file size in bytes.
    pub size_bytes: u64,
    /// Starting byte offset.
    pub offset_bytes: u64,
    /// Exact source bytes covered by `content` (`0` when `is_binary == true`).
    pub bytes_read: usize,
    /// `true` when binary data was detected.
    pub is_binary: bool,
    /// `true` when additional bytes remain past `offset_bytes + bytes_read`.
    pub truncated: bool,
    /// UTF-8 content slice (`None` when `is_binary == true`).
    pub content: Option<String>,
}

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

/// Capability-confined handle to a single workspace directory.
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
        if root.as_os_str().is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "workspace directory path must not be empty".to_owned(),
            ));
        }
        std::fs::create_dir_all(root).map_err(|err| {
            WorkspaceError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "failed to create workspace directory '{}': {err}",
                    root.display()
                ),
            ))
        })?;
        Self::open_existing(root)
    }

    /// Opens an existing directory without creating it, returning a clear error if the path is
    /// missing, not a directory, or inaccessible (used for startup `StateStore` recovery and
    /// `create_if_missing == false` upserts).
    pub fn open_existing(root: &Path) -> Result<Self> {
        if root.as_os_str().is_empty() {
            return Err(WorkspaceError::InvalidArgument(
                "workspace directory path must not be empty".to_owned(),
            ));
        }
        let meta = std::fs::metadata(root).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => WorkspaceError::NotFound(format!(
                "workspace directory '{}' does not exist",
                root.display()
            )),
            _ => WorkspaceError::Io(std::io::Error::new(
                err.kind(),
                format!(
                    "cannot access workspace directory '{}': {err}",
                    root.display()
                ),
            )),
        })?;
        if !meta.is_dir() {
            return Err(WorkspaceError::InvalidArgument(format!(
                "workspace path '{}' is not a directory",
                root.display()
            )));
        }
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

    /// Returns the canonical absolute host path of this directory root.
    #[inline]
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Resolves an optional relative `cwd` strictly inside this directory, verifying that the
    /// target exists, is a directory, and does not escape via symlinks.
    pub fn resolve_cwd(&self, raw_cwd: Option<&str>) -> Result<PathBuf> {
        let Some(raw) = raw_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(self.canonical_root.clone());
        };
        let clean = sanitize_relative_path(raw, true)?;
        self.resolve_cwd_clean(&clean, raw)
    }

    pub(crate) fn resolve_cwd_clean(&self, clean: &Path, raw: &str) -> Result<PathBuf> {
        if clean.as_os_str().is_empty() {
            return Ok(self.canonical_root.clone());
        }

        let meta = self.dir.metadata(clean).map_err(|err| {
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
            .join(clean)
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

    /// Reads a confined regular file inside this directory with FIFO/device/symlink protection
    /// and an optional byte ceiling (`0` = unlimited).
    ///
    /// Uses `cap-std` `metadata()` (`fstatat`) **before** `open()` so named pipes (`mkfifo`)
    /// are rejected immediately without blocking the worker task on `open(O_RDONLY)`.
    pub fn read_regular_file(&self, raw_path: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let clean = sanitize_relative_path(raw_path, false)?;
        self.read_regular_file_clean(&clean, raw_path, max_bytes)
    }

    pub(crate) fn read_regular_file_clean(
        &self,
        clean: &Path,
        raw_path: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let pre_meta = self
            .dir
            .metadata(clean)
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
            .open(clean)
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

    /// Atomically writes `bytes` to `raw_path` inside this directory (`temp -> sync_all -> rename`)
    /// through `cap-std`, creating missing parent directories inside the workspace boundary.
    pub fn write_file_atomic(
        &self,
        raw_path: &str,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<PathBuf> {
        let clean = sanitize_relative_path(raw_path, false)?;
        self.write_file_atomic_clean(&clean, raw_path, bytes, overwrite)?;
        Ok(clean)
    }

    pub(crate) fn write_file_atomic_clean(
        &self,
        clean: &Path,
        raw_path: &str,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<()> {
        if let Ok(existing) = self.dir.symlink_metadata(clean) {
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

        if let Err(err) = self.dir.rename(&tmp_rel, &self.dir, clean) {
            let _ = self.dir.remove_file(&tmp_rel);
            return Err(map_cap_err(
                &err,
                raw_path,
                "cannot commit downloaded file into workspace",
            ));
        }

        Ok(())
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
        self.collect_skill_tree_clean(&clean, raw_path, max_files, max_total_bytes)
    }

    pub(crate) fn collect_skill_tree_clean(
        &self,
        clean: &Path,
        raw_path: &str,
        max_files: usize,
        max_total_bytes: u64,
    ) -> Result<Vec<CollectedWorkspaceFile>> {
        let meta = if clean.as_os_str().is_empty() {
            self.dir.dir_metadata().map_err(|err| {
                map_cap_err(&err, raw_path, "cannot stat workspace root directory")
            })?
        } else {
            self.dir
                .symlink_metadata(clean)
                .map_err(|err| map_cap_err(&err, raw_path, "cannot inspect skill path"))?
        };
        if meta.file_type().is_symlink() {
            return Err(WorkspaceError::PathViolation(format!(
                "skill path '{raw_path}' must not be a symlink"
            )));
        }
        if meta.is_file() {
            let bytes = self.read_regular_file_clean(clean, raw_path, max_total_bytes)?;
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
                .open_dir(clean)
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

    /// Lists entries inside a confined directory strictly through `cap-std` handles.
    pub fn list_entries(
        &self,
        raw_path: Option<&str>,
        recursive: bool,
        max_depth: Option<usize>,
        include_hidden: bool,
        limit: Option<usize>,
    ) -> Result<(String, Vec<WorkspaceFsEntry>, bool)> {
        let raw = raw_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let clean = sanitize_relative_path(raw, true)?;
        let display_path = if clean.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            clean.to_string_lossy().replace('\\', "/")
        };
        let (entries, truncated) = self.list_entries_clean(
            &clean,
            raw,
            &display_path,
            recursive,
            max_depth,
            include_hidden,
            limit,
        )?;
        Ok((display_path, entries, truncated))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn list_entries_clean(
        &self,
        clean: &Path,
        raw: &str,
        display_path: &str,
        recursive: bool,
        max_depth: Option<usize>,
        include_hidden: bool,
        limit: Option<usize>,
    ) -> Result<(Vec<WorkspaceFsEntry>, bool)> {
        let start_dir = if clean.as_os_str().is_empty() {
            self.dir.try_clone()?
        } else {
            let meta = self
                .dir
                .symlink_metadata(clean)
                .map_err(|err| map_cap_err(&err, raw, "cannot access workspace directory"))?;
            if meta.file_type().is_symlink() {
                return Err(WorkspaceError::PathViolation(format!(
                    "workspace directory '{raw}' must not be a symlink"
                )));
            }
            if !meta.is_dir() {
                return Err(WorkspaceError::InvalidArgument(format!(
                    "workspace path '{raw}' is not a directory"
                )));
            }
            self.dir
                .open_dir(clean)
                .map_err(|err| map_cap_err(&err, raw, "cannot open workspace directory"))?
        };

        let depth_cap = if recursive {
            max_depth.unwrap_or(3).clamp(1, MAX_FS_LIST_DEPTH)
        } else {
            1
        };
        let entry_limit = limit
            .unwrap_or(DEFAULT_FS_LIST_LIMIT)
            .clamp(1, MAX_FS_LIST_LIMIT);
        let prefix = if display_path == "." {
            ""
        } else {
            display_path
        };

        let mut entries = Vec::new();
        let mut truncated = false;
        walk_list_dir(
            &start_dir,
            prefix,
            1,
            depth_cap,
            include_hidden,
            entry_limit,
            &mut entries,
            &mut truncated,
        )?;
        Ok((entries, truncated))
    }

    /// Reads a bounded preview slice of a confined regular file (`offset_bytes`, `max_bytes`).
    pub fn read_file_slice(
        &self,
        raw_path: &str,
        offset_bytes: u64,
        max_bytes: usize,
    ) -> Result<WorkspaceFileSlice> {
        let clean = sanitize_relative_path(raw_path, false)?;
        let normalized_path = clean.to_string_lossy().replace('\\', "/");
        self.read_file_slice_clean(&clean, raw_path, normalized_path, offset_bytes, max_bytes)
    }

    pub(crate) fn read_file_slice_clean(
        &self,
        clean: &Path,
        raw_path: &str,
        display_path: String,
        offset_bytes: u64,
        max_bytes: usize,
    ) -> Result<WorkspaceFileSlice> {
        let pre_meta = self
            .dir
            .metadata(clean)
            .map_err(|err| map_cap_err(&err, raw_path, "cannot access workspace file"))?;
        if !pre_meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "workspace path '{raw_path}' is not a regular file (directories, FIFOs, sockets, and devices are rejected)"
            )));
        }
        let size_bytes = pre_meta.len();
        let budget = max_bytes.clamp(1, MAX_CLIENT_READ_BYTES);

        let mut file = self
            .dir
            .open(clean)
            .map_err(|err| map_cap_err(&err, raw_path, "cannot open workspace file"))?;
        let post_meta = file.metadata()?;
        if !post_meta.is_file() {
            return Err(WorkspaceError::PathViolation(format!(
                "workspace path '{raw_path}' changed to a non-regular file"
            )));
        }

        if offset_bytes >= size_bytes {
            let mime = detect_mime(Path::new(&display_path), &[]);
            return Ok(WorkspaceFileSlice {
                path: display_path,
                mime,
                size_bytes,
                offset_bytes,
                bytes_read: 0,
                is_binary: false,
                truncated: false,
                content: Some(String::new()),
            });
        }

        // Sniff file head once when reading past offset 0 so magic-byte MIME detection stays accurate.
        let mut head_probe = [0_u8; 512];
        let head_len = if offset_bytes > 0 {
            file.read(&mut head_probe)?
        } else {
            0
        };

        file.seek(SeekFrom::Start(offset_bytes))?;
        let mut raw = Vec::new();
        let cap = u64::try_from(budget.saturating_add(4)).unwrap_or(u64::MAX);
        std::io::Read::by_ref(&mut file)
            .take(cap)
            .read_to_end(&mut raw)?;

        let mime_sample = if offset_bytes == 0 {
            raw.as_slice()
        } else {
            &head_probe[..head_len]
        };
        let mime = detect_mime(Path::new(&display_path), mime_sample);

        let check_window = &raw[..raw.len().min(budget)];
        let is_binary = is_binary_preview(&mime, mime_sample, check_window);
        if is_binary {
            return Ok(WorkspaceFileSlice {
                path: display_path,
                mime,
                size_bytes,
                offset_bytes,
                bytes_read: 0,
                is_binary: true,
                truncated: false,
                content: None,
            });
        }

        let (text, consumed) = decode_preview_utf8(&raw, budget.min(raw.len()));
        let truncated =
            offset_bytes.saturating_add(u64::try_from(consumed).unwrap_or(0)) < size_bytes;
        Ok(WorkspaceFileSlice {
            path: display_path,
            mime,
            size_bytes,
            offset_bytes,
            bytes_read: consumed,
            is_binary: false,
            truncated,
            content: Some(text),
        })
    }
}

/// Multi-directory capability-confined container (`root + extra_dirs`) serving as the single
/// authoritative path boundary for a logical workspace across `exec.cwd`, `pull_blob`,
/// `push_blob`, `fs.list`, `fs.read`, `fs.export_blob`, and `install_skill`.
#[derive(Debug)]
pub struct WorkspaceDirs {
    root: WorkspaceDir,
    extra_dirs: Vec<WorkspaceDir>,
}

impl WorkspaceDirs {
    /// Opens `root` and every `extra_dirs` path (creating missing directories only when
    /// `create_if_missing == true`), deduplicating identical canonical directories.
    pub fn open(root: &Path, extra_dirs: &[PathBuf], create_if_missing: bool) -> Result<Self> {
        let open_one = |p: &Path| {
            if create_if_missing {
                WorkspaceDir::open(p)
            } else {
                WorkspaceDir::open_existing(p)
            }
        };
        let primary = open_one(root)?;
        let mut opened_extras = Vec::with_capacity(extra_dirs.len());
        for extra in extra_dirs {
            let dir = open_one(extra)?;
            let canon = dir.canonical_root();
            if canon == primary.canonical_root()
                || opened_extras
                    .iter()
                    .any(|existing: &WorkspaceDir| existing.canonical_root() == canon)
            {
                continue;
            }
            opened_extras.push(dir);
        }
        Ok(Self {
            root: primary,
            extra_dirs: opened_extras,
        })
    }

    /// Opens the built-in `"default"` workspace: creates `root` (`--workdir`) if missing, while
    /// opening any attached `extra_dirs` with [`WorkspaceDir::open_existing`].
    pub fn open_default(root: &Path, extra_dirs: &[PathBuf]) -> Result<Self> {
        let primary = WorkspaceDir::open(root)?;
        let mut opened_extras = Vec::with_capacity(extra_dirs.len());
        for extra in extra_dirs {
            let dir = WorkspaceDir::open_existing(extra)?;
            let canon = dir.canonical_root();
            if canon == primary.canonical_root()
                || opened_extras
                    .iter()
                    .any(|existing: &WorkspaceDir| existing.canonical_root() == canon)
            {
                continue;
            }
            opened_extras.push(dir);
        }
        Ok(Self {
            root: primary,
            extra_dirs: opened_extras,
        })
    }

    /// Opens an existing logical workspace without creating any directories.
    pub fn open_existing(root: &Path, extra_dirs: &[PathBuf]) -> Result<Self> {
        Self::open(root, extra_dirs, false)
    }

    /// Returns the canonical absolute host path of the primary workspace root.
    #[inline]
    #[must_use]
    pub fn canonical_root(&self) -> &Path {
        self.root.canonical_root()
    }

    /// Returns the canonical absolute host paths of all attached `extra_dirs`.
    #[must_use]
    pub fn extra_canonical_roots(&self) -> Vec<PathBuf> {
        self.extra_dirs
            .iter()
            .map(|d| d.canonical_root().to_path_buf())
            .collect()
    }

    /// Resolves `raw_path` into `(target_dir, clean_relative_path, normalized_display_path)`:
    /// - Empty (when `allow_empty`) or relative paths resolve against `self.root`;
    /// - Absolute paths reject any `..` traversal component and match the longest canonical root
    ///   prefix across `[self.root, self.extra_dirs...]` using component-aware `Path::strip_prefix`;
    /// - Returns relative POSIX display paths for `self.root` and canonical absolute paths for `extra_dirs`.
    pub fn resolve_target<'a>(
        &'a self,
        raw_path: &str,
        allow_empty: bool,
    ) -> Result<(&'a WorkspaceDir, PathBuf, String)> {
        if raw_path.bytes().any(|b| b == 0) {
            return Err(WorkspaceError::PathViolation(
                "workspace path must not contain NUL bytes".to_owned(),
            ));
        }

        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            if allow_empty {
                return Ok((&self.root, PathBuf::new(), ".".to_owned()));
            }
            return Err(WorkspaceError::InvalidArgument(
                "workspace path must not be empty".to_owned(),
            ));
        }

        if is_absolute_workspace_input(trimmed) {
            return self.resolve_absolute_target(trimmed, raw_path, allow_empty);
        }

        let clean = sanitize_relative_path(trimmed, allow_empty)?;
        let display = if clean.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            clean.to_string_lossy().replace('\\', "/")
        };
        Ok((&self.root, clean, display))
    }

    fn resolve_absolute_target<'a>(
        &'a self,
        trimmed: &str,
        raw_path: &str,
        allow_empty: bool,
    ) -> Result<(&'a WorkspaceDir, PathBuf, String)> {
        let candidate = Path::new(trimmed);
        if path_contains_parent_dir(candidate) {
            return Err(WorkspaceError::PathViolation(format!(
                "workspace path '{raw_path}' escapes workspace boundary via '..'"
            )));
        }

        let matched = self.match_longest_canonical_prefix(candidate).or_else(|| {
            canonicalize_existing_ancestor(candidate)
                .and_then(|resolved| self.match_longest_canonical_prefix(&resolved))
        });

        let Some((target_dir, is_primary, rel_tail)) = matched else {
            return Err(WorkspaceError::PathViolation(format!(
                "absolute path '{raw_path}' is outside the workspace directories"
            )));
        };

        let clean = if rel_tail.as_os_str().is_empty() {
            if !allow_empty {
                return Err(WorkspaceError::InvalidArgument(format!(
                    "workspace file path '{raw_path}' must reference a file, not a workspace directory"
                )));
            }
            PathBuf::new()
        } else {
            let tail_str = rel_tail.to_string_lossy();
            sanitize_relative_path(&tail_str, allow_empty)?
        };

        let display = if is_primary {
            if clean.as_os_str().is_empty() {
                ".".to_owned()
            } else {
                clean.to_string_lossy().replace('\\', "/")
            }
        } else {
            let base = target_dir
                .canonical_root()
                .to_string_lossy()
                .replace('\\', "/");
            if clean.as_os_str().is_empty() {
                base
            } else if base == "/" {
                format!("/{}", clean.to_string_lossy().replace('\\', "/"))
            } else {
                format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    clean.to_string_lossy().replace('\\', "/")
                )
            }
        };

        Ok((target_dir, clean, display))
    }

    fn match_longest_canonical_prefix<'a>(
        &'a self,
        candidate: &Path,
    ) -> Option<(&'a WorkspaceDir, bool, PathBuf)> {
        let mut best: Option<(&'a WorkspaceDir, bool, usize, PathBuf)> = None;

        let all_dirs = std::iter::once((&self.root, true))
            .chain(self.extra_dirs.iter().map(|dir| (dir, false)));

        for (dir, is_primary) in all_dirs {
            if let Ok(rel) = candidate.strip_prefix(dir.canonical_root()) {
                let prefix_len = dir.canonical_root().as_os_str().len();
                let replace = best
                    .as_ref()
                    .is_none_or(|(_, _, best_len, _)| prefix_len > *best_len);
                if replace {
                    best = Some((dir, is_primary, prefix_len, rel.to_path_buf()));
                }
            }
        }

        best.map(|(dir, is_primary, _, rel)| (dir, is_primary, rel))
    }

    /// Validates a file path prior to starting network I/O (e.g. `pull_blob`), returning its
    /// normalized display path.
    pub fn validate_path_before_transfer(&self, raw_path: &str) -> Result<String> {
        let (_, _, display) = self.resolve_target(raw_path, false)?;
        Ok(display)
    }

    /// Resolves an optional `cwd` (relative to primary root or absolute inside `root + extra_dirs`)
    /// into `(canonical_cwd, normalized_display_cwd)`.
    pub fn resolve_cwd(&self, raw_cwd: Option<&str>) -> Result<(PathBuf, String)> {
        let Some(raw) = raw_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok((self.root.canonical_root().to_path_buf(), ".".to_owned()));
        };
        let (target_dir, clean, display) = self.resolve_target(raw, true)?;
        let resolved = target_dir.resolve_cwd_clean(&clean, raw)?;
        Ok((resolved, display))
    }

    /// Reads a confined regular file from `root` or any `extra_dirs`, returning
    /// `(normalized_display_path, bytes)`.
    pub fn read_regular_file(&self, raw_path: &str, max_bytes: u64) -> Result<(String, Vec<u8>)> {
        let (target_dir, clean, display) = self.resolve_target(raw_path, false)?;
        let bytes = target_dir.read_regular_file_clean(&clean, raw_path, max_bytes)?;
        Ok((display, bytes))
    }

    /// Atomically writes `bytes` into `root` or any `extra_dirs`, returning the normalized display path.
    pub fn write_file_atomic(
        &self,
        raw_path: &str,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<String> {
        let (target_dir, clean, display) = self.resolve_target(raw_path, false)?;
        target_dir.write_file_atomic_clean(&clean, raw_path, bytes, overwrite)?;
        Ok(display)
    }

    /// Walks a confined skill directory or single file inside `root` or any `extra_dirs`.
    pub fn collect_skill_tree(
        &self,
        raw_path: &str,
        max_files: usize,
        max_total_bytes: u64,
    ) -> Result<Vec<CollectedWorkspaceFile>> {
        let (target_dir, clean, _) = self.resolve_target(raw_path, true)?;
        target_dir.collect_skill_tree_clean(&clean, raw_path, max_files, max_total_bytes)
    }

    /// Lists entries inside a confined directory across `root` or any `extra_dirs`.
    pub fn list_entries(
        &self,
        raw_path: Option<&str>,
        recursive: bool,
        max_depth: Option<usize>,
        include_hidden: bool,
        limit: Option<usize>,
    ) -> Result<(String, Vec<WorkspaceFsEntry>, bool)> {
        let raw = raw_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let (target_dir, clean, display_path) = self.resolve_target(raw, true)?;
        let (entries, truncated) = target_dir.list_entries_clean(
            &clean,
            raw,
            &display_path,
            recursive,
            max_depth,
            include_hidden,
            limit,
        )?;
        Ok((display_path, entries, truncated))
    }

    /// Reads a bounded preview slice of a confined regular file across `root` or any `extra_dirs`.
    pub fn read_file_slice(
        &self,
        raw_path: &str,
        offset_bytes: u64,
        max_bytes: usize,
    ) -> Result<WorkspaceFileSlice> {
        let (target_dir, clean, display_path) = self.resolve_target(raw_path, false)?;
        target_dir.read_file_slice_clean(&clean, raw_path, display_path, offset_bytes, max_bytes)
    }
}

fn is_absolute_workspace_input(raw: &str) -> bool {
    if raw.starts_with('/') {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn path_contains_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|comp| matches!(comp, Component::ParentDir))
}

/// Resolves symlinked ancestor segments (for example `/var` -> `/private/var` on macOS) without
/// requiring the leaf file or intermediate subdirectories to exist yet.
fn canonicalize_existing_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = path.canonicalize() {
        return Some(canon);
    }
    let mut cur = path;
    let mut tail_parts: Vec<std::ffi::OsString> = Vec::new();
    while let Some(parent) = cur.parent() {
        let name = cur.file_name()?;
        tail_parts.push(name.to_os_string());
        if let Ok(mut canon) = parent.canonicalize() {
            for part in tail_parts.into_iter().rev() {
                canon.push(part);
            }
            return Some(canon);
        }
        cur = parent;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn walk_list_dir(
    dir: &Dir,
    prefix: &str,
    depth: usize,
    max_depth: usize,
    include_hidden: bool,
    limit: usize,
    out: &mut Vec<WorkspaceFsEntry>,
    truncated: &mut bool,
) -> Result<()> {
    let mut children: Vec<(std::ffi::OsString, String, WorkspaceFsEntry)> = Vec::new();
    for entry in dir.entries()? {
        let entry = entry?;
        let os_name = entry.file_name();
        let Some(name_str) = os_name.to_str() else {
            continue;
        };
        if !include_hidden && name_str.starts_with('.') {
            continue;
        }
        let Ok(meta) = dir.symlink_metadata(&os_name) else {
            continue;
        };
        let ft = meta.file_type();
        let (kind, size_bytes, executable) = if ft.is_symlink() {
            (WorkspaceFsEntryKind::Symlink, 0, false)
        } else if ft.is_dir() {
            (WorkspaceFsEntryKind::Dir, 0, false)
        } else if ft.is_file() {
            (
                WorkspaceFsEntryKind::File,
                meta.len(),
                is_cap_executable(&meta),
            )
        } else {
            (WorkspaceFsEntryKind::Other, 0, false)
        };
        let name_owned = name_str.to_owned();
        let rel = if prefix.is_empty() {
            name_owned.clone()
        } else if prefix == "/" {
            format!("/{name_owned}")
        } else {
            format!("{}/{name_owned}", prefix.trim_end_matches('/'))
        };
        let modified_ms = cap_modified_ms(&meta);
        children.push((
            os_name,
            rel.clone(),
            WorkspaceFsEntry {
                path: rel,
                name: name_owned,
                kind,
                size_bytes,
                modified_ms,
                executable,
            },
        ));
    }

    children.sort_by(|a, b| {
        let a_dir = a.2.kind == WorkspaceFsEntryKind::Dir;
        let b_dir = b.2.kind == WorkspaceFsEntryKind::Dir;
        b_dir.cmp(&a_dir).then_with(|| a.2.name.cmp(&b.2.name))
    });

    for (os_name, rel, item) in children {
        if out.len() >= limit {
            *truncated = true;
            return Ok(());
        }
        let is_dir = item.kind == WorkspaceFsEntryKind::Dir;
        out.push(item);
        if is_dir
            && depth < max_depth
            && let Ok(sub) = dir.open_dir(&os_name)
        {
            walk_list_dir(
                &sub,
                &rel,
                depth + 1,
                max_depth,
                include_hidden,
                limit,
                out,
                truncated,
            )?;
            if *truncated {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn cap_modified_ms(meta: &Metadata) -> Option<i64> {
    let ts = meta.modified().ok()?;
    let dur = ts.into_std().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_millis()).ok()
}

fn is_binary_preview(mime: &str, head_sample: &[u8], slice: &[u8]) -> bool {
    if slice.contains(&0) {
        return true;
    }
    if let Some(kind) = infer::get(head_sample) {
        let m = kind.mime_type();
        if !m.starts_with("text/")
            && !matches!(
                m,
                "application/json"
                    | "application/xml"
                    | "application/toml"
                    | "application/yaml"
                    | "application/javascript"
                    | "image/svg+xml"
            )
        {
            return true;
        }
    }
    mime == "application/octet-stream"
}

fn decode_preview_utf8(bytes: &[u8], max_bytes: usize) -> (String, usize) {
    if bytes.is_empty() || max_bytes == 0 {
        return (String::new(), 0);
    }
    let limit = bytes.len().min(max_bytes);
    let candidate = &bytes[..limit];
    match std::str::from_utf8(candidate) {
        Ok(valid) => (valid.to_owned(), valid.len()),
        Err(err) => {
            if err.error_len().is_none() && err.valid_up_to() > 0 {
                let valid = &candidate[..err.valid_up_to()];
                (
                    String::from_utf8_lossy(valid).into_owned(),
                    err.valid_up_to(),
                )
            } else {
                (String::from_utf8_lossy(candidate).into_owned(), limit)
            }
        }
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
