// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared out-of-process extension contracts, environment variable names, and hardened `.tar.gz`
//! bundle packaging/extraction helpers used symmetrically by `oms` (`ExtensionHost`), `om`
//! (`om ext install` & external `om-<name>` dispatch), and standalone Rust extensions.

use std::fs::{self, File};
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use proto::{EXTENSION_MANIFEST_FILE, ExtensionManifest};

use crate::error::{HostError, Result};
use crate::fs::{ensure_secure_dir, write_bytes_atomic};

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

/// Active resolved O-Machine server HTTP(S) endpoint URL injected into `om-<name>`.
pub const OMACHINE_CLI_ENV_ENDPOINT: &str = "OMACHINE_ENDPOINT";
/// Active resolved bearer token injected into `om-<name>`.
pub const OMACHINE_CLI_ENV_TOKEN: &str = "OMACHINE_TOKEN";
/// Optional pinned [`proto::MachineId`] from the active paired profile.
pub const OMACHINE_CLI_ENV_MACHINE_ID: &str = "OMACHINE_MACHINE_ID";
/// Optional active paired machine alias from `machines.toml`.
pub const OMACHINE_CLI_ENV_MACHINE: &str = "OMACHINE_MACHINE";
/// Resolved client home directory (`--cli-dir` / `~/.o-machine`).
pub const OMACHINE_CLI_ENV_DIR: &str = "OMACHINE_CLI_DIR";
/// Set to `"1"` when the operator invoked `om --json <name> ...`.
pub const OMACHINE_CLI_ENV_JSON: &str = "OMACHINE_JSON";

/// Allowlisted safe ambient OS environment variables inherited by hardened child processes
/// (`ExtensionHost` extensions and `stdio` MCP servers).
///
/// Strictly excludes LLM provider API keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`),
/// cloud credentials (`AWS_*`), and `OMACHINE_*` operational variables.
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

/// Safety ceilings enforced when extracting untrusted `.tar.gz` extension bundles.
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

/// Loads and validates `<bundle_dir>/extension.toml`.
pub fn load_extension_manifest_from_dir(bundle_dir: &Path) -> Result<ExtensionManifest> {
    let path = bundle_dir.join(EXTENSION_MANIFEST_FILE);
    let raw = fs::read_to_string(&path)?;
    parse_extension_manifest(&raw)
}

/// Packages a local extension bundle directory (containing `extension.toml` and its relative
/// `runtime.command` / optional `runtime.cli_command`) into a compressed `.tar.gz` archive.
pub fn pack_extension_bundle_tar_gz(src_dir: &Path) -> Result<(ExtensionManifest, Vec<u8>)> {
    let manifest = load_extension_manifest_from_dir(src_dir)?;
    let cmd_path = src_dir.join(&manifest.runtime.command);
    if !cmd_path.is_file() {
        return Err(HostError::Serialization(format!(
            "runtime.command '{}' does not exist inside bundle '{}'",
            manifest.runtime.command,
            src_dir.display()
        )));
    }
    if let Some(cli_cmd) = &manifest.runtime.cli_command
        && !src_dir.join(cli_cmd).is_file()
    {
        return Err(HostError::Serialization(format!(
            "runtime.cli_command '{cli_cmd}' does not exist inside bundle '{}'",
            src_dir.display()
        )));
    }

    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut tar_builder = tar::Builder::new(encoder);
    tar_builder.follow_symlinks(false);
    append_dir_recursive(&mut tar_builder, src_dir, Path::new(""))?;
    let encoder = tar_builder.into_inner()?;
    let bytes = encoder.finish()?;
    Ok((manifest, bytes))
}

/// Reads and validates `extension.toml` directly from a `.tar.gz` bundle archive without writing to disk.
pub fn read_manifest_from_tar_gz(archive_bytes: &[u8]) -> Result<ExtensionManifest> {
    let decoder = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    for entry_res in archive.entries()? {
        let entry = entry_res?;
        let rel = clean_archive_rel_path(&entry.path()?)?;
        if rel == Path::new(EXTENSION_MANIFEST_FILE) && entry.header().entry_type().is_file() {
            let mut raw = String::new();
            entry.take(256 * 1024).read_to_string(&mut raw)?;
            return parse_extension_manifest(&raw);
        }
    }
    Err(HostError::Serialization(format!(
        "extension bundle archive is missing '{EXTENSION_MANIFEST_FILE}'"
    )))
}

/// Extracts a single named regular file (such as `runtime.cli_command`) from a `.tar.gz` bundle.
pub fn extract_file_from_tar_gz(
    archive_bytes: &[u8],
    rel_target: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let target = clean_archive_rel_path(Path::new(rel_target))?;
    let decoder = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    for entry_res in archive.entries()? {
        let entry = entry_res?;
        let rel = clean_archive_rel_path(&entry.path()?)?;
        if rel == target && entry.header().entry_type().is_file() {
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
            return Ok(buf);
        }
    }
    Err(HostError::Serialization(format!(
        "extension bundle archive is missing '{rel_target}'"
    )))
}

/// Safely extracts a `.tar.gz` extension bundle into `dest_dir`, rejecting path traversal,
/// symlinks/hardlinks, device nodes, and decompression bombs, then validates `extension.toml`
/// and verifies the declared `runtime.command` file exists.
pub fn extract_extension_bundle_tar_gz(
    archive_bytes: &[u8],
    dest_dir: &Path,
    limits: BundleLimits,
) -> Result<ExtensionManifest> {
    ensure_secure_dir(dest_dir)?;
    let decoder = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    let mut total_bytes: u64 = 0;
    let mut entry_count: usize = 0;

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
        #[cfg(unix)]
        let raw_mode = entry.header().mode().unwrap_or(0o600);
        let rel = clean_archive_rel_path(&entry.path()?)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);
        if entry_type.is_dir() {
            ensure_secure_dir(&target)?;
        } else if entry_type.is_file() {
            let remaining = limits.max_uncompressed_bytes.saturating_sub(total_bytes);
            let mut buf = Vec::new();
            entry
                .take(remaining.saturating_add(1))
                .read_to_end(&mut buf)?;
            let written = u64::try_from(buf.len()).unwrap_or(u64::MAX);
            total_bytes = total_bytes.saturating_add(written);
            if total_bytes > limits.max_uncompressed_bytes {
                return Err(HostError::Serialization(format!(
                    "extension bundle exceeds uncompressed size limit ({} bytes)",
                    limits.max_uncompressed_bytes
                )));
            }
            if let Some(parent) = target.parent() {
                ensure_secure_dir(parent)?;
            }
            let mut file = File::create(&target)?;
            file.write_all(&buf)?;
            file.sync_all()?;
            #[cfg(unix)]
            apply_safe_unix_file_mode(&target, raw_mode)?;
        } else {
            return Err(HostError::Serialization(format!(
                "extension bundle contains unsupported entry type at '{}' (symlinks and special files forbidden)",
                rel.display()
            )));
        }
    }

    let manifest = load_extension_manifest_from_dir(dest_dir)?;
    let cmd_path = dest_dir.join(&manifest.runtime.command);
    if !cmd_path.is_file() {
        return Err(HostError::Serialization(format!(
            "extracted bundle is missing runtime.command '{}'",
            manifest.runtime.command
        )));
    }
    #[cfg(unix)]
    set_executable_0700(&cmd_path)?;
    Ok(manifest)
}

/// Atomically installs a CLI helper binary (`om-<id>`) at `dest_path` with `0700` executable permissions.
pub fn install_executable_atomic(dest_path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest_path.parent() {
        ensure_secure_dir(parent)?;
    }
    write_bytes_atomic(dest_path, bytes)?;
    #[cfg(unix)]
    set_executable_0700(dest_path)?;
    Ok(())
}

fn append_dir_recursive<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    abs_dir: &Path,
    rel_prefix: &Path,
) -> Result<()> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(abs_dir)?.collect::<std::io::Result<_>>()?;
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

#[cfg(unix)]
fn apply_safe_unix_file_mode(path: &Path, raw_mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if (raw_mode & 0o111) != 0 {
        0o700
    } else {
        0o600
    };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(unix)]
fn set_executable_0700(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
