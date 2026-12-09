// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared out-of-process extension environment variable contracts (always available) and hardened
//! `.tar.gz` bundle packaging/extraction helpers (`bundle` feature) used symmetrically by `oms`
//! (`ExtensionHost`), `om` (`om ext install` & external `om-<name>` dispatch), and standalone
//! Rust extensions.

use std::path::Path;

use crate::error::Result;
use crate::fs::write_executable_0700_atomic;

#[cfg(feature = "bundle")]
mod bundle_io {
    use std::collections::HashSet;
    use std::fmt::Write as _;
    use std::fs::{self, File, OpenOptions};
    use std::io::{Cursor, Read as _, Write as _};
    use std::path::{Component, Path, PathBuf};

    use flate2::Compression;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use proto::{
        BUNDLE_SIGNATURE_FILE, BundleSignature, EXTENSION_MANIFEST_FILE, ExtensionManifest,
        current_platform_target,
    };
    use sha2::{Digest as _, Sha256};

    use crate::error::{HostError, Result};
    use crate::fs::ensure_secure_dir;

    /// Maximum permitted raw `extension.toml` size in bytes (`256 KiB`).
    pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

    /// Safety ceilings enforced when inspecting or extracting untrusted `.tar.gz` extension bundles.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BundleLimits {
        /// Maximum total uncompressed bytes extracted across all entries (`256 MiB` default).
        pub max_uncompressed_bytes: u64,
        /// Maximum number of files/directories inside a single bundle (`1024` default).
        pub max_entries: usize,
    }

    impl Default for BundleLimits {
        fn default() -> Self {
            Self {
                max_uncompressed_bytes: 256 * 1024 * 1024,
                max_entries: 1_024,
            }
        }
    }

    /// Computes lowercase hex SHA-256 over raw manifest bytes.
    #[must_use]
    pub fn sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    /// Parses and validates an [`ExtensionManifest`] from a UTF-8 TOML string.
    pub fn parse_extension_manifest(raw: &str) -> Result<ExtensionManifest> {
        let manifest: ExtensionManifest = toml::from_str(raw).map_err(|err| {
            HostError::Serialization(format!("invalid {EXTENSION_MANIFEST_FILE}: {err}"))
        })?;
        manifest.validate().map_err(|msg| {
            HostError::Serialization(format!("invalid {EXTENSION_MANIFEST_FILE}: {msg}"))
        })?;
        Ok(manifest)
    }

    /// Loads and validates an `extension.toml` manifest from an explicit file path.
    pub fn load_extension_manifest_from_file(path: &Path) -> Result<ExtensionManifest> {
        let (manifest, _) = load_extension_manifest_with_sha256_from_file(path)?;
        Ok(manifest)
    }

    /// Loads, validates, and hashes an `extension.toml` manifest from an explicit file path.
    pub fn load_extension_manifest_with_sha256_from_file(
        path: &Path,
    ) -> Result<(ExtensionManifest, String)> {
        let file = File::open(path)?;
        let mut raw_bytes = Vec::new();
        file.take(MAX_MANIFEST_BYTES.saturating_add(1))
            .read_to_end(&mut raw_bytes)?;
        if u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
            return Err(HostError::Serialization(format!(
                "{EXTENSION_MANIFEST_FILE} exceeds maximum size ({MAX_MANIFEST_BYTES} bytes)"
            )));
        }
        let raw = std::str::from_utf8(&raw_bytes).map_err(|err| {
            HostError::Serialization(format!(
                "{EXTENSION_MANIFEST_FILE} is not valid UTF-8: {err}"
            ))
        })?;
        let manifest = parse_extension_manifest(raw)?;
        Ok((manifest, sha256_hex(&raw_bytes)))
    }

    /// Loads and validates `<bundle_dir>/extension.toml`.
    pub fn load_extension_manifest_from_dir(bundle_dir: &Path) -> Result<ExtensionManifest> {
        let (manifest, _) = load_extension_manifest_with_sha256_from_dir(bundle_dir)?;
        Ok(manifest)
    }

    /// Loads, validates, and hashes `<bundle_dir>/extension.toml`.
    pub fn load_extension_manifest_with_sha256_from_dir(
        bundle_dir: &Path,
    ) -> Result<(ExtensionManifest, String)> {
        load_extension_manifest_with_sha256_from_file(&bundle_dir.join(EXTENSION_MANIFEST_FILE))
    }

    /// Packages a local extension bundle directory (containing `extension.toml` and every declared
    /// `runtime.command` / `runtime.cli_command` across top-level and `runtime.targets`) into a
    /// compressed `.tar.gz` archive.
    pub fn pack_extension_bundle_tar_gz(src_dir: &Path) -> Result<(ExtensionManifest, Vec<u8>)> {
        let manifest = load_extension_manifest_from_dir(src_dir)?;
        for (field, rel_path) in manifest.runtime.declared_bundle_paths() {
            if !src_dir.join(rel_path).is_file() {
                return Err(HostError::Serialization(format!(
                    "{field} '{rel_path}' does not exist inside bundle '{}'",
                    src_dir.display()
                )));
            }
        }

        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar_builder = tar::Builder::new(encoder);
        tar_builder.follow_symlinks(false);
        append_dir_recursive(&mut tar_builder, src_dir, Path::new(""))?;
        let encoder = tar_builder.into_inner()?;
        let bytes = encoder.finish()?;
        Ok((manifest, bytes))
    }

    /// Reads, validates, and hashes `extension.toml` directly from a `.tar.gz` bundle archive,
    /// scanning the full archive to reject duplicate normalized paths and unsafe entries.
    pub fn read_manifest_with_sha256_from_tar_gz(
        archive_bytes: &[u8],
    ) -> Result<(ExtensionManifest, String)> {
        let limits = BundleLimits::default();
        let decoder = GzDecoder::new(Cursor::new(archive_bytes));
        let mut archive = tar::Archive::new(decoder);
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut entry_count: usize = 0;
        let mut found_manifest: Option<Vec<u8>> = None;

        for entry_res in archive.entries()? {
            entry_count += 1;
            if entry_count > limits.max_entries {
                return Err(HostError::Serialization(format!(
                    "extension bundle exceeds maximum entry count ({})",
                    limits.max_entries
                )));
            }
            let entry = entry_res?;
            let entry_type = entry.header().entry_type();
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(HostError::Serialization(
                    "extension bundle contains unsupported entry type (symlinks and special files forbidden)"
                        .to_owned(),
                ));
            }
            let rel = clean_archive_rel_path(&entry.path()?)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            if !seen_paths.insert(rel.clone()) {
                return Err(HostError::Serialization(format!(
                    "extension bundle contains duplicate path '{}'",
                    rel.display()
                )));
            }
            if rel == Path::new(EXTENSION_MANIFEST_FILE) && entry_type.is_file() {
                let mut raw_bytes = Vec::new();
                entry
                    .take(MAX_MANIFEST_BYTES.saturating_add(1))
                    .read_to_end(&mut raw_bytes)?;
                if u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
                    return Err(HostError::Serialization(format!(
                        "{EXTENSION_MANIFEST_FILE} exceeds maximum size ({MAX_MANIFEST_BYTES} bytes)"
                    )));
                }
                found_manifest = Some(raw_bytes);
            }
        }

        let raw_bytes = found_manifest.ok_or_else(|| {
            HostError::Serialization(format!(
                "extension bundle archive is missing '{EXTENSION_MANIFEST_FILE}'"
            ))
        })?;
        let raw = std::str::from_utf8(&raw_bytes).map_err(|err| {
            HostError::Serialization(format!(
                "{EXTENSION_MANIFEST_FILE} is not valid UTF-8: {err}"
            ))
        })?;
        let manifest = parse_extension_manifest(raw)?;
        Ok((manifest, sha256_hex(&raw_bytes)))
    }

    /// Extracts a single named regular file (such as `runtime.cli_command`) from a `.tar.gz` bundle,
    /// scanning the entire archive to reject duplicate paths and entry-count bombs.
    pub fn extract_file_from_tar_gz(
        archive_bytes: &[u8],
        rel_target: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let target = clean_archive_rel_path(Path::new(rel_target))?;
        let limits = BundleLimits::default();
        let decoder = GzDecoder::new(Cursor::new(archive_bytes));
        let mut archive = tar::Archive::new(decoder);
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut entry_count: usize = 0;
        let mut extracted: Option<Vec<u8>> = None;

        for entry_res in archive.entries()? {
            entry_count += 1;
            if entry_count > limits.max_entries {
                return Err(HostError::Serialization(format!(
                    "extension bundle exceeds maximum entry count ({})",
                    limits.max_entries
                )));
            }
            let entry = entry_res?;
            let entry_type = entry.header().entry_type();
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(HostError::Serialization(
                    "extension bundle contains unsupported entry type (symlinks and special files forbidden)"
                        .to_owned(),
                ));
            }
            let rel = clean_archive_rel_path(&entry.path()?)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            if !seen_paths.insert(rel.clone()) {
                return Err(HostError::Serialization(format!(
                    "extension bundle contains duplicate path '{}'",
                    rel.display()
                )));
            }
            if rel == target && entry_type.is_file() {
                let size = entry.header().size()?;
                if size > max_bytes {
                    return Err(HostError::Serialization(format!(
                        "bundle entry '{rel_target}' exceeds maximum size ({max_bytes} bytes)"
                    )));
                }
                let mut buf = Vec::new();
                entry
                    .take(max_bytes.saturating_add(1))
                    .read_to_end(&mut buf)?;
                if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
                    return Err(HostError::Serialization(format!(
                        "bundle entry '{rel_target}' exceeds maximum size ({max_bytes} bytes)"
                    )));
                }
                extracted = Some(buf);
            }
        }
        extracted.ok_or_else(|| {
            HostError::Serialization(format!(
                "extension bundle archive is missing '{rel_target}'"
            ))
        })
    }

    /// Safely extracts a `.tar.gz` extension bundle into `dest_dir`, rejecting path traversal,
    /// duplicate entries, symlinks/hardlinks, device nodes, and decompression bombs, then validates
    /// `extension.toml` and returns `(manifest, manifest_sha256)`.
    pub fn extract_extension_bundle_tar_gz(
        archive_bytes: &[u8],
        dest_dir: &Path,
        limits: BundleLimits,
    ) -> Result<(ExtensionManifest, String)> {
        extract_extension_bundle_tar_gz_reader(Cursor::new(archive_bytes), dest_dir, limits)
    }

    /// Streaming reader variant of [`extract_extension_bundle_tar_gz`] that extracts directly from
    /// any `Read` source (such as a downloaded temp file) in bounded memory without double-buffering
    /// large archives in RAM.
    pub fn extract_extension_bundle_tar_gz_reader<R: std::io::Read>(
        reader: R,
        dest_dir: &Path,
        limits: BundleLimits,
    ) -> Result<(ExtensionManifest, String)> {
        ensure_secure_dir(dest_dir)?;
        let decoder = GzDecoder::new(reader);
        let mut archive = tar::Archive::new(decoder);
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut total_bytes: u64 = 0;
        let mut entry_count: usize = 0;
        let mut copy_buf = vec![0_u8; 64 * 1024];

        for entry_res in archive.entries()? {
            entry_count += 1;
            if entry_count > limits.max_entries {
                return Err(HostError::Serialization(format!(
                    "extension bundle exceeds maximum entry count ({})",
                    limits.max_entries
                )));
            }
            let mut entry = entry_res?;
            let entry_type = entry.header().entry_type();
            if !entry_type.is_file() && !entry_type.is_dir() {
                return Err(HostError::Serialization(format!(
                    "extension bundle contains unsupported non-regular entry '{}'",
                    entry.path()?.display()
                )));
            }
            #[cfg(unix)]
            let raw_mode = entry.header().mode().unwrap_or(0o600);
            let rel = clean_archive_rel_path(&entry.path()?)?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            if !seen_paths.insert(rel.clone()) {
                return Err(HostError::Serialization(format!(
                    "extension bundle contains duplicate path '{}'",
                    rel.display()
                )));
            }
            let target = dest_dir.join(&rel);
            if entry_type.is_dir() {
                ensure_secure_dir(&target)?;
            } else if entry_type.is_file() {
                if let Some(parent) = target.parent() {
                    ensure_secure_dir(parent)?;
                }
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                let safe_mode = if (raw_mode & 0o111) != 0 {
                    0o700
                } else {
                    0o600
                };
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    opts.mode(safe_mode);
                }
                let mut file = opts.open(&target)?;
                loop {
                    let n = entry.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    let chunk_len = u64::try_from(n).unwrap_or(u64::MAX);
                    total_bytes = total_bytes.saturating_add(chunk_len);
                    if total_bytes > limits.max_uncompressed_bytes {
                        drop(file);
                        let _ = fs::remove_file(&target);
                        return Err(HostError::Serialization(format!(
                            "extension bundle exceeds uncompressed size limit ({} bytes)",
                            limits.max_uncompressed_bytes
                        )));
                    }
                    file.write_all(&copy_buf[..n])?;
                }
                file.sync_all()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    file.set_permissions(fs::Permissions::from_mode(safe_mode))?;
                }
            }
        }

        let (manifest, manifest_sha256) = load_extension_manifest_with_sha256_from_dir(dest_dir)?;
        let platform = current_platform_target();
        let (cmd_rel, _) = manifest
            .runtime
            .resolve_server_command(&platform)
            .map_err(HostError::Serialization)?;
        let cmd_path = dest_dir.join(cmd_rel);
        if !cmd_path.is_file() {
            return Err(HostError::Serialization(format!(
                "extracted bundle is missing server command '{cmd_rel}' for platform '{platform}'"
            )));
        }
        #[cfg(unix)]
        set_executable_0700(&cmd_path)?;
        Ok((manifest, manifest_sha256))
    }

    fn append_dir_recursive<W: std::io::Write>(
        builder: &mut tar::Builder<W>,
        abs_dir: &Path,
        rel_prefix: &Path,
    ) -> Result<()> {
        let mut entries: Vec<fs::DirEntry> =
            fs::read_dir(abs_dir)?.collect::<std::io::Result<_>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);

        for entry in entries {
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.file_type().is_symlink() {
                return Err(HostError::Serialization(format!(
                    "extension bundle contains forbidden symlink '{}'",
                    entry.path().display()
                )));
            }
            let rel_path = if rel_prefix.as_os_str().is_empty() {
                PathBuf::from(entry.file_name())
            } else {
                rel_prefix.join(entry.file_name())
            };
            if meta.is_dir() {
                builder.append_dir(&rel_path, entry.path())?;
                append_dir_recursive(builder, &entry.path(), &rel_path)?;
            } else if meta.is_file() {
                let mut file = File::open(entry.path())?;
                builder.append_file(&rel_path, &mut file)?;
            }
        }
        Ok(())
    }

    fn clean_archive_rel_path(path: &Path) -> Result<PathBuf> {
        let mut clean = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => clean.push(seg),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(HostError::Serialization(format!(
                        "extension bundle contains unsafe path '{}'",
                        path.display()
                    )));
                }
            }
        }
        Ok(clean)
    }

    /// Summary statistics produced by [`snapshot_dir_cow_or_copy`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SnapshotCopyStats {
        /// Total logical bytes snapshotted across all regular files.
        pub total_bytes: u64,
        /// Number of regular files snapshotted.
        pub files_copied: usize,
        /// `true` when at least one file used OS copy-on-write reflink (`clonefile` / `FICLONE`).
        pub cow_used: bool,
        /// Number of bytes written via non-CoW regular copy fallback.
        pub non_cow_bytes: u64,
    }

    /// Reads an optional embedded `SIGNATURE.json` from an extracted bundle directory.
    pub fn read_bundle_signature_from_dir(bundle_dir: &Path) -> Result<Option<BundleSignature>> {
        let path = bundle_dir.join(BUNDLE_SIGNATURE_FILE);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let sig: BundleSignature = serde_json::from_str(&raw).map_err(|err| {
            HostError::Serialization(format!("invalid {BUNDLE_SIGNATURE_FILE}: {err}"))
        })?;
        Ok(Some(sig))
    }

    /// Reads an optional embedded `SIGNATURE.json` directly from a `.tar.gz` bundle archive.
    pub fn read_bundle_signature_from_tar_gz(
        archive_bytes: &[u8],
    ) -> Result<Option<BundleSignature>> {
        match extract_file_from_tar_gz(archive_bytes, BUNDLE_SIGNATURE_FILE, MAX_MANIFEST_BYTES) {
            Ok(bytes) => {
                let sig: BundleSignature = serde_json::from_slice(&bytes).map_err(|err| {
                    HostError::Serialization(format!("invalid {BUNDLE_SIGNATURE_FILE}: {err}"))
                })?;
                Ok(Some(sig))
            }
            Err(HostError::Serialization(msg)) if msg.contains("not found") => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Recursively snapshots directory `src` into a fresh `0700` directory `dst` using OS
    /// copy-on-write reflinks (`clonefile` on macOS APFS, `FICLONE` on Linux Btrfs/XFS via
    /// `reflink-copy`) whenever supported, falling back to regular `fs::copy` + `sync_all` when
    /// the filesystem lacks `CoW` support.
    ///
    /// Non-CoW fallback enforces `max_non_cow_bytes` strictly so snapshotting a large `data/`
    /// directory on a non-CoW filesystem fails closed before exhausting host disk space.
    // Source: reflink-copy (`clonefile` / `FICLONE`) — https://docs.rs/reflink-copy/
    // Derived: zero-`unsafe` per-file CoW reflink with bounded non-CoW copy+fsync fallback.
    pub fn snapshot_dir_cow_or_copy(
        src: &Path,
        dst: &Path,
        max_non_cow_bytes: u64,
    ) -> Result<SnapshotCopyStats> {
        ensure_secure_dir(dst)?;
        let mut stats = SnapshotCopyStats {
            total_bytes: 0,
            files_copied: 0,
            cow_used: false,
            non_cow_bytes: 0,
        };
        if !src.exists() {
            return Ok(stats);
        }
        snapshot_dir_recursive(src, dst, max_non_cow_bytes, &mut stats)?;
        Ok(stats)
    }

    fn snapshot_dir_recursive(
        src: &Path,
        dst: &Path,
        max_non_cow_bytes: u64,
        stats: &mut SnapshotCopyStats,
    ) -> Result<()> {
        let mut entries: Vec<fs::DirEntry> =
            fs::read_dir(src)?.collect::<std::result::Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);

        for entry in entries {
            let file_type = entry.file_type()?;
            let src_path = entry.path();
            let dst_path = dst.join(entry.file_name());
            if file_type.is_symlink() {
                return Err(HostError::Serialization(format!(
                    "refusing to snapshot symlink '{}' inside extension data directory",
                    src_path.display()
                )));
            }
            if file_type.is_dir() {
                ensure_secure_dir(&dst_path)?;
                snapshot_dir_recursive(&src_path, &dst_path, max_non_cow_bytes, stats)?;
            } else if file_type.is_file() {
                let file_len = entry.metadata()?.len();
                stats.total_bytes = stats.total_bytes.saturating_add(file_len);
                stats.files_copied += 1;
                if reflink_copy::reflink(&src_path, &dst_path).is_ok() {
                    stats.cow_used = true;
                } else {
                    stats.non_cow_bytes = stats.non_cow_bytes.saturating_add(file_len);
                    if stats.non_cow_bytes > max_non_cow_bytes {
                        let _ = fs::remove_dir_all(dst);
                        return Err(HostError::Serialization(format!(
                            "extension data snapshot exceeds non-CoW limit ({} bytes > {max_non_cow_bytes} bytes); raise OMACHINE_EXT_MAX_SNAPSHOT_MB or pass --skip-data-snapshot",
                            stats.non_cow_bytes
                        )));
                    }
                    fs::copy(&src_path, &dst_path)?;
                    let dst_file = File::open(&dst_path)?;
                    dst_file.sync_all()?;
                }
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn set_executable_0700(path: &Path) -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
}

#[cfg(feature = "bundle")]
pub use bundle_io::{
    BundleLimits, MAX_MANIFEST_BYTES, SnapshotCopyStats, extract_extension_bundle_tar_gz,
    extract_extension_bundle_tar_gz_reader, extract_file_from_tar_gz,
    load_extension_manifest_from_dir, load_extension_manifest_from_file,
    load_extension_manifest_with_sha256_from_dir, load_extension_manifest_with_sha256_from_file,
    pack_extension_bundle_tar_gz, parse_extension_manifest, read_bundle_signature_from_dir,
    read_bundle_signature_from_tar_gz, read_manifest_with_sha256_from_tar_gz, sha256_hex,
    snapshot_dir_cow_or_copy,
};

/// Shared environment variable prefix reserved for O-Machine runtime controls (`"OMACHINE_"`).
pub const OMACHINE_ENV_PREFIX: &str = "OMACHINE_";

// ── Supervised Extension Process Environment Variables (oms -> extension) ────

/// Loopback HTTP(S) base URL of the supervising `oms` server (e.g. `"http://127.0.0.1:8080"`).
pub const OMACHINE_EXT_ENDPOINT: &str = "OMACHINE_EXT_ENDPOINT";
/// Ephemeral in-memory least-privilege bearer token minted by `ExtensionHost` for one process run.
pub const OMACHINE_EXT_TOKEN: &str = "OMACHINE_EXT_TOKEN";
/// Canonical extension identifier from `extension.toml` (e.g. `"mcp"`).
pub const OMACHINE_EXT_ID: &str = "OMACHINE_EXT_ID";
/// Authoritative `SourceId` bound to the ephemeral token (e.g. `"ext:mcp"`).
pub const OMACHINE_EXT_SOURCE_ID: &str = "OMACHINE_EXT_SOURCE_ID";
/// Private `0700` scratch/cache directory for this extension (`<data-dir>/extensions/<id>/data`).
pub const OMACHINE_EXT_DATA_DIR: &str = "OMACHINE_EXT_DATA_DIR";
/// Sandboxed agent workspace directory (`<data-dir>/workspace`).
pub const OMACHINE_EXT_WORKSPACE_DIR: &str = "OMACHINE_EXT_WORKSPACE_DIR";

// ── External CLI Subcommand Environment Variables (om -> om-<name>) ──────────

/// Active O-Machine server HTTP(S) endpoint URL (or comma-separated ordered failover endpoint list)
/// injected into `om-<name>`.
pub const OMACHINE_CLI_ENV_ENDPOINT: &str = "OMACHINE_ENDPOINT";
/// Active resolved bearer token injected into `om-<name>`.
pub const OMACHINE_CLI_ENV_TOKEN: &str = "OMACHINE_TOKEN";
/// Optional pinned `MachineId` from the active paired profile.
pub const OMACHINE_CLI_ENV_MACHINE_ID: &str = "OMACHINE_MACHINE_ID";
/// Optional active paired machine alias from `machines.toml`.
pub const OMACHINE_CLI_ENV_MACHINE: &str = "OMACHINE_MACHINE";
/// Resolved client home directory (`--cli-dir` / `~/.o-machine`).
pub const OMACHINE_CLI_ENV_DIR: &str = "OMACHINE_CLI_DIR";
/// Set to `"1"` when the operator invoked `om --json <name> ...`.
pub const OMACHINE_CLI_ENV_JSON: &str = "OMACHINE_JSON";
/// Set to `"1"` / `"true"` to explicitly permit transmitting bearer tokens over non-loopback
/// plaintext `http://`/`ws://` endpoints (propagated from `om` to companion `om-<name>` CLIs).
pub const OMACHINE_CLI_ENV_ALLOW_INSECURE_HTTP: &str = "OMACHINE_ALLOW_INSECURE_HTTP";

/// Allowlisted safe ambient OS environment variables inherited by hardened child processes
/// (`ExtensionHost` extensions and `stdio` MCP servers).
///
/// Strictly excludes LLM provider API keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`),
/// cloud credentials (`AWS_*`), dynamic linker vars (`LD_*`/`DYLD_*`), and `OMACHINE_*` variables.
pub const SAFE_CHILD_BASELINE_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TERM",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SYSTEMROOT",
    "COMSPEC",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];

/// Atomically installs a CLI helper binary (`om-<id>`) at `dest_path` with `0700` executable
/// permissions enforced on the staging file before atomic rename.
pub fn install_executable_atomic(dest_path: &Path, bytes: &[u8]) -> Result<()> {
    write_executable_0700_atomic(dest_path, bytes)
}
