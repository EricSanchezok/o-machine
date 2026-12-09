// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reproducible extension lockfile contracts (`ExtensionLockfile`, `LockedExtensionEntry`)
//! persisted automatically at `<data-dir>/extensions/extensions.lock` and synchronized across
//! hosts via `om ext lock {export, sync [--prune]}`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::contract::ContractId;
use crate::id::{ExtensionId, PackageId};

/// Current schema version for `<data-dir>/extensions/extensions.lock`.
pub const EXTENSION_LOCKFILE_SCHEMA_VERSION: u32 = 1;

/// Canonical filename of the host-maintained reproducible extension lockfile.
pub const EXTENSION_LOCKFILE_NAME: &str = "extensions.lock";

/// Single pinned extension entry inside [`ExtensionLockfile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedExtensionEntry {
    /// Host-assigned local mount identifier (`ExtensionId`).
    pub id: ExtensionId,
    /// Global publisher-scoped package identifier (`<publisher>/<name>`).
    pub package: PackageId,
    /// Installed `SemVer` version string.
    pub version: String,
    /// Whether this extension is enabled on the host.
    pub enabled: bool,
    /// Target host `<os>-<arch>` platform string.
    pub platform: String,
    /// Optional remote download URL from which the archive was fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Optional lowercase 64-hex SHA-256 digest of the installed `.tar.gz` archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    /// Lowercase 64-hex SHA-256 digest of the installed `extension.toml`.
    pub manifest_sha256: String,
    /// Optional trusted Ed25519 key identifier that verified the installed bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// Optional Base64URL-no-pad Ed25519 signature over the canonical bundle signing payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Versioned contracts provided by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub provides: BTreeSet<ContractId>,
    /// Hard versioned contracts required by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub requires: BTreeSet<ContractId>,
    /// Soft optional versioned contracts declared by this extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional: BTreeSet<ContractId>,
}

/// Authoritative reproducible lockfile describing all installed host-supervised extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionLockfile {
    /// Lockfile schema version (must equal [`EXTENSION_LOCKFILE_SCHEMA_VERSION`]).
    #[serde(default = "default_lockfile_schema_version")]
    pub schema_version: u32,
    /// Generation timestamp in Unix epoch milliseconds.
    pub generated_at_ms: i64,
    /// Host Extension Plane `api_level` active when this lockfile was produced.
    pub api_level: u32,
    /// Canonical host `<os>-<arch>` platform target.
    pub platform: String,
    /// Installed extension entries sorted deterministically by `id`.
    #[serde(default)]
    pub extensions: Vec<LockedExtensionEntry>,
}

const fn default_lockfile_schema_version() -> u32 {
    EXTENSION_LOCKFILE_SCHEMA_VERSION
}

impl ExtensionLockfile {
    /// Validates schema version, duplicate IDs, and SHA-256 digests.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EXTENSION_LOCKFILE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported extensions.lock schema_version {} (expected {EXTENSION_LOCKFILE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let mut seen = BTreeSet::new();
        for entry in &self.extensions {
            if !seen.insert(entry.id.as_str()) {
                return Err(format!(
                    "duplicate extension id '{}' in extensions.lock",
                    entry.id
                ));
            }
            if !super::is_valid_sha256_hex(&entry.manifest_sha256) {
                return Err(format!(
                    "invalid manifest_sha256 '{}' for '{}' in extensions.lock",
                    entry.manifest_sha256, entry.id
                ));
            }
            if let Some(archive_sha) = &entry.archive_sha256
                && !super::is_valid_sha256_hex(archive_sha)
            {
                return Err(format!(
                    "invalid archive_sha256 '{archive_sha}' for '{}' in extensions.lock",
                    entry.id
                ));
            }
        }
        Ok(())
    }
}
