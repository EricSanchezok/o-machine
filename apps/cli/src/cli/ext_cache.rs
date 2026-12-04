// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Single-track content-addressed companion CLI cache (`extensions/cache/<id>/<version>/<sha256>/`)
//! paired with per-machine version bindings (`extensions/bindings.toml`), SHA-256 execution
//! integrity verification, and reference-counted garbage collection on uninstall.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use host::extension::{install_executable_atomic, sha256_hex};
use host::fs::write_bytes_atomic;
use proto::{ExtensionId, MachineId, current_platform_target};
use serde::{Deserialize, Serialize};

use crate::env::is_executable_file;
use crate::error::{CliError, Result};
use crate::layout::ClientLayout;

/// Current schema version for `extensions/bindings.toml`.
pub const EXTENSION_BINDINGS_SCHEMA_VERSION: u32 = 1;

/// Binding scope key used when installing/invoking extensions in stateless `--endpoint` ad-hoc mode.
pub const ADHOC_SCOPE_KEY: &str = "_adhoc";

const BINDINGS_HEADER: &str = "\
# O-Machine CLI per-machine companion extension CLI bindings (auto-managed).\n\
# Cached binaries live under extensions/cache/<id>/<version>/<sha256>/.\n\n";

/// Pinned companion CLI cache entry bound to one `(machine_scope, extension_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachedCliBinding {
    /// Manifest `SemVer` string from `extension.toml`.
    pub version: String,
    /// Lowercase SHA-256 hex digest of the cached companion CLI executable.
    pub sha256: String,
    /// Client platform target (`<os>-<arch>`) of the cached binary.
    pub platform: String,
    /// Last binding update timestamp in Unix epoch milliseconds.
    pub updated_at_ms: i64,
}

/// Top-level `extensions/bindings.toml` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionBindings {
    /// Schema version (must equal [`EXTENSION_BINDINGS_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Map of `<machine_id | "_adhoc"> -> (<extension_id> -> CachedCliBinding)`.
    #[serde(default)]
    pub machines: BTreeMap<String, BTreeMap<String, CachedCliBinding>>,
}

impl Default for ExtensionBindings {
    fn default() -> Self {
        Self {
            schema_version: EXTENSION_BINDINGS_SCHEMA_VERSION,
            machines: BTreeMap::new(),
        }
    }
}

/// Canonical binding scope key for an optional paired [`MachineId`].
#[must_use]
pub fn binding_scope_key(machine_id: Option<&MachineId>) -> String {
    machine_id.map_or_else(|| ADHOC_SCOPE_KEY.to_owned(), |id| id.as_str().to_owned())
}

/// Content-addressed companion CLI cache and multi-machine binding manager.
#[derive(Debug, Clone)]
pub struct ExtensionCliCache {
    layout: ClientLayout,
}

impl ExtensionCliCache {
    /// Creates an [`ExtensionCliCache`] backed by `layout`.
    #[must_use]
    pub fn from_layout(layout: &ClientLayout) -> Self {
        Self {
            layout: layout.clone(),
        }
    }

    /// Loads `extensions/bindings.toml`, returning an empty default if absent.
    pub fn load_bindings(&self) -> Result<ExtensionBindings> {
        let path = self.layout.extension_bindings_path();
        if !path.exists() {
            return Ok(ExtensionBindings::default());
        }
        let raw = fs::read_to_string(&path)?;
        let parsed: ExtensionBindings = toml::from_str(&raw).map_err(|err| {
            CliError::Store(format!("invalid TOML in '{}': {err}", path.display()))
        })?;
        if parsed.schema_version != EXTENSION_BINDINGS_SCHEMA_VERSION {
            return Err(CliError::Store(format!(
                "unsupported {} schema_version {} (expected {EXTENSION_BINDINGS_SCHEMA_VERSION})",
                path.display(),
                parsed.schema_version
            )));
        }
        Ok(parsed)
    }

    /// Installs `cli_bytes` into `extensions/cache/<id>/<version>/<sha256>/om-<id>` atomically,
    /// binds `(scope_key, id)` in `bindings.toml`, and garbage-collects any superseded cache entry
    /// that is no longer referenced by any other machine.
    pub fn install(
        &self,
        scope_key: &str,
        id: &ExtensionId,
        version: &str,
        platform: &str,
        cli_bytes: &[u8],
        now_ms: i64,
    ) -> Result<PathBuf> {
        self.layout.ensure_directories()?;
        let digest = sha256_hex(cli_bytes);
        let dest = self
            .layout
            .extension_cache_cli_path(id.as_str(), version, &digest)?;

        let needs_write = match fs::read(&dest) {
            Ok(existing) => sha256_hex(&existing) != digest || !is_executable_file(&dest),
            Err(_) => true,
        };
        if needs_write {
            install_executable_atomic(&dest, cli_bytes)?;
        }

        let mut bindings = self.load_bindings()?;
        let prev = bindings
            .machines
            .entry(scope_key.to_owned())
            .or_default()
            .insert(
                id.as_str().to_owned(),
                CachedCliBinding {
                    version: version.to_owned(),
                    sha256: digest.clone(),
                    platform: platform.to_owned(),
                    updated_at_ms: now_ms,
                },
            );
        self.save_bindings(&bindings)?;

        if let Some(old) = prev
            && (old.version != version || old.sha256 != digest)
        {
            self.gc_if_unreferenced(&bindings, id.as_str(), &old);
        }
        Ok(dest)
    }

    /// Resolves and SHA-256-verifies the cached companion CLI for `(scope_key, id)`.
    ///
    /// Lookup order:
    /// 1. Exact binding for `scope_key` (active paired machine or `"_adhoc"`).
    /// 2. Most recently updated cached binding for `id` on the current client platform (useful for
    ///    `om <name> --help` or another machine sharing the same extension without re-installing).
    pub fn resolve(&self, scope_key: Option<&str>, id: &ExtensionId) -> Result<Option<PathBuf>> {
        let bindings = self.load_bindings()?;
        let exact = scope_key
            .and_then(|key| bindings.machines.get(key))
            .and_then(|exts| exts.get(id.as_str()));

        let chosen = if let Some(entry) = exact {
            Some(entry)
        } else {
            let current_platform = current_platform_target();
            bindings
                .machines
                .values()
                .filter_map(|exts| exts.get(id.as_str()))
                .filter(|b| b.platform == current_platform)
                .max_by_key(|b| b.updated_at_ms)
        };
        let Some(binding) = chosen else {
            return Ok(None);
        };

        let path =
            self.layout
                .extension_cache_cli_path(id.as_str(), &binding.version, &binding.sha256)?;
        if !path.is_file() {
            return Ok(None);
        }
        let disk_bytes = fs::read(&path)?;
        let actual_sha = sha256_hex(&disk_bytes);
        if actual_sha != binding.sha256 {
            return Err(CliError::Store(format!(
                "cached companion CLI '{}' failed SHA-256 integrity verification (expected {}, got {}); re-install with 'om ext install'",
                path.display(),
                binding.sha256,
                actual_sha
            )));
        }
        if !is_executable_file(&path) {
            return Err(CliError::Store(format!(
                "cached companion CLI '{}' is not executable",
                path.display()
            )));
        }
        Ok(Some(path))
    }

    /// Removes `(scope_key, id)` from `bindings.toml` and deletes the cached binary directory iff
    /// no other machine binding still references the same `(id, version, sha256)`.
    pub fn unbind_and_gc(&self, scope_key: &str, id: &ExtensionId) -> Result<bool> {
        let mut bindings = self.load_bindings()?;
        let removed = bindings
            .machines
            .get_mut(scope_key)
            .and_then(|exts| exts.remove(id.as_str()));
        let Some(removed) = removed else {
            return Ok(false);
        };
        if bindings
            .machines
            .get(scope_key)
            .is_some_and(BTreeMap::is_empty)
        {
            bindings.machines.remove(scope_key);
        }
        self.save_bindings(&bindings)?;
        self.gc_if_unreferenced(&bindings, id.as_str(), &removed);
        Ok(true)
    }

    fn save_bindings(&self, bindings: &ExtensionBindings) -> Result<()> {
        self.layout.ensure_directories()?;
        let body = toml::to_string_pretty(bindings).map_err(|err| {
            CliError::Store(format!("serialize extension bindings failed: {err}"))
        })?;
        let mut full = String::with_capacity(BINDINGS_HEADER.len() + body.len());
        full.push_str(BINDINGS_HEADER);
        full.push_str(&body);
        write_bytes_atomic(&self.layout.extension_bindings_path(), full.as_bytes())?;
        Ok(())
    }

    fn gc_if_unreferenced(&self, bindings: &ExtensionBindings, id: &str, entry: &CachedCliBinding) {
        let still_referenced = bindings.machines.values().any(|exts| {
            exts.get(id)
                .is_some_and(|b| b.version == entry.version && b.sha256 == entry.sha256)
        });
        if still_referenced {
            return;
        }
        let Ok(bin_path) = self
            .layout
            .extension_cache_cli_path(id, &entry.version, &entry.sha256)
        else {
            return;
        };
        if let Some(sha_dir) = bin_path.parent() {
            let _ = fs::remove_dir_all(sha_dir);
            prune_empty_ancestors(sha_dir.parent(), &self.layout.extension_cache_dir());
        }
    }
}

fn prune_empty_ancestors(start: Option<&Path>, stop_at: &Path) {
    let mut cur = start;
    while let Some(dir) = cur {
        if dir == stop_at {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}
