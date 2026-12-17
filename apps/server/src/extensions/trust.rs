// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-side Ed25519 extension trust ring (`<data-dir>/extensions/trust.json`) and fail-closed
//! bundle signature verification enforcing [`ExtensionTrustPolicy`].

use std::fs;
use std::path::PathBuf;
use std::sync::RwLock;

use host::fs::{ensure_secure_dir, write_json_atomic};
use proto::extension::trust::{BundleSignatureClaim, verify_trusted_bundle_signature};
use proto::{
    BundleSignature, ExtensionInstallRequest, ExtensionManifest, ExtensionTrustAddRequest,
    ExtensionTrustPolicy, ExtensionTrustStore, TrustedKeyRecord, current_platform_target,
};

use crate::error::{Result, ServerError};

/// Verified cryptographic provenance attached to an installed extension bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct VerifiedSignatureMeta {
    pub(crate) key_id: Option<String>,
    pub(crate) signature: Option<String>,
}

/// Manages `<data-dir>/extensions/trust.json` and enforces [`ExtensionTrustPolicy`] during installs.
#[derive(Debug)]
pub(crate) struct ExtensionTrustManager {
    trust_path: PathBuf,
    policy: ExtensionTrustPolicy,
    store: RwLock<ExtensionTrustStore>,
}

impl ExtensionTrustManager {
    /// Loads `<extensions_dir>/trust.json`, or seeds O-Machine's built-in official release key in
    /// memory when absent so fresh hosts verify signed official releases out of the box (explicit
    /// `remove_key` persists `trust.json` so operator removals survive restarts).
    pub(crate) fn load(trust_path: PathBuf, policy: ExtensionTrustPolicy) -> Result<Self> {
        let store = if trust_path.is_file() {
            let raw = fs::read_to_string(&trust_path)?;
            let parsed: ExtensionTrustStore = serde_json::from_str(&raw).map_err(|err| {
                ServerError::Config(format!(
                    "corrupt extension trust store '{}': {err}",
                    trust_path.display()
                ))
            })?;
            parsed.validate().map_err(ServerError::Config)?;
            parsed
        } else {
            ExtensionTrustStore::with_official_release_key()
        };
        Ok(Self {
            trust_path,
            policy,
            store: RwLock::new(store),
        })
    }

    /// Returns a cloned snapshot of all trusted keys and persisted registry sequence watermarks.
    #[must_use]
    pub(crate) fn snapshot(&self) -> ExtensionTrustStore {
        self.store
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Adds or replaces a trusted Ed25519 verifying key and atomically persists `trust.json`.
    pub(crate) fn add_key(
        &self,
        req: ExtensionTrustAddRequest,
        now_ms: i64,
    ) -> Result<TrustedKeyRecord> {
        let record = TrustedKeyRecord {
            key_id: req.key_id.trim().to_owned(),
            public_key: req.public_key.trim().to_owned(),
            publishers: req.publishers,
            role: req.role,
            added_at_ms: now_ms,
            label: req.label.and_then(|l| {
                let t = l.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }),
        };
        record.validate().map_err(ServerError::Validation)?;
        let mut guard = self
            .store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = guard.clone();
        next.upsert_key(record.clone())
            .map_err(ServerError::Validation)?;
        self.persist_locked(&next)?;
        *guard = next;
        Ok(record)
    }

    /// Removes a trusted Ed25519 key by `key_id` and atomically persists `trust.json`.
    pub(crate) fn remove_key(&self, key_id: &str) -> Result<bool> {
        let trimmed = key_id.trim();
        if trimmed.is_empty() {
            return Err(ServerError::InvalidArgument(
                "trust key_id must not be empty".to_owned(),
            ));
        }
        let mut guard = self
            .store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = guard.clone();
        let removed = next.remove_key(trimmed);
        if removed {
            self.persist_locked(&next)?;
            *guard = next;
        }
        Ok(removed)
    }

    /// Monotonically advances the recorded anti-rollback sequence watermark for `registry_url`
    /// and atomically persists `trust.json` when strictly increased.
    pub(crate) fn advance_registry_watermark(
        &self,
        registry_url: &str,
        sequence: u64,
    ) -> Result<u64> {
        let mut guard = self
            .store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = guard.clone();
        let (watermark, changed) = next
            .advance_registry_watermark(registry_url, sequence)
            .map_err(ServerError::Validation)?;
        if changed {
            self.persist_locked(&next)?;
            *guard = next;
        }
        Ok(watermark)
    }

    /// Verifies cryptographic signature provenance for a staged bundle under [`Self::policy`].
    ///
    /// - Whenever a signature is supplied (via request or embedded `SIGNATURE.json`), strict
    ///   Ed25519 verification against a trusted key authorized for `manifest.extension.package`
    ///   is ALWAYS enforced.
    /// - When no signature is present:
    ///   - `ExtensionTrustPolicy::Enforced`: rejected unconditionally.
    ///   - `ExtensionTrustPolicy::Strict`: remote `Url` installs are rejected unconditionally;
    ///     local `Blob` installs require explicit `req.allow_unsigned == true`.
    pub(crate) fn verify_staged_bundle(
        &self,
        manifest: &ExtensionManifest,
        archive_sha256: &str,
        manifest_sha256: &str,
        embedded_sig: Option<&BundleSignature>,
        req: &ExtensionInstallRequest,
        is_remote: bool,
    ) -> Result<VerifiedSignatureMeta> {
        let host_platform = current_platform_target();
        let resolved: Option<(String, String, String)> = match (&req.key_id, &req.signature) {
            (Some(k), Some(s)) => Some((k.trim().to_owned(), s.trim().to_owned(), host_platform)),
            (Some(_), None) | (None, Some(_)) => {
                return Err(ServerError::Validation(
                    "ext.install requires both 'key_id' and 'signature' together when supplying a detached signature".to_owned(),
                ));
            }
            (None, None) => {
                if let Some(sig) = embedded_sig {
                    if sig.package != manifest.extension.package {
                        return Err(ServerError::Validation(format!(
                            "embedded SIGNATURE.json package '{}' does not match manifest package '{}'",
                            sig.package, manifest.extension.package
                        )));
                    }
                    if sig.version != manifest.extension.version {
                        return Err(ServerError::Validation(format!(
                            "embedded SIGNATURE.json version '{}' does not match manifest version '{}'",
                            sig.version, manifest.extension.version
                        )));
                    }
                    if !sig.manifest_sha256.eq_ignore_ascii_case(manifest_sha256) {
                        return Err(ServerError::Validation(
                            "embedded SIGNATURE.json manifest_sha256 does not match extracted extension.toml".to_owned(),
                        ));
                    }
                    if let Some(expected_arch) = &sig.archive_sha256
                        && !expected_arch.eq_ignore_ascii_case(archive_sha256)
                    {
                        return Err(ServerError::Validation(
                            "embedded SIGNATURE.json archive_sha256 does not match downloaded archive".to_owned(),
                        ));
                    }
                    if sig.platform != "any" && sig.platform != host_platform {
                        return Err(ServerError::Validation(format!(
                            "embedded SIGNATURE.json targets platform '{}' (host is '{host_platform}')",
                            sig.platform
                        )));
                    }
                    Some((
                        sig.key_id.clone(),
                        sig.signature.clone(),
                        sig.platform.clone(),
                    ))
                } else {
                    None
                }
            }
        };

        if let Some((key_id, signature, signed_platform)) = resolved {
            let store = self
                .store
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Embedded signatures inside `.tar.gz` cannot commit to the outer archive digest;
            // sign over `archive_sha256` when provided externally, or `"embedded"` sentinel when
            // embedded inside the archive without outer `archive_sha256`.
            let digest_for_claim = match (&req.signature, embedded_sig) {
                (None, Some(sig)) => sig.archive_sha256.as_deref().unwrap_or("embedded"),
                (Some(_), _) | (None, None) => archive_sha256,
            };
            verify_trusted_bundle_signature(
                &store,
                &BundleSignatureClaim {
                    package: &manifest.extension.package,
                    version: &manifest.extension.version,
                    platform: &signed_platform,
                    archive_sha256: digest_for_claim,
                    manifest_sha256,
                    key_id: &key_id,
                    signature: &signature,
                },
            )
            .map_err(ServerError::Validation)?;
            return Ok(VerifiedSignatureMeta {
                key_id: Some(key_id),
                signature: Some(signature),
            });
        }

        // No signature supplied — enforce fail-closed trust policy.
        match self.policy {
            ExtensionTrustPolicy::Enforced => Err(ServerError::Validation(format!(
                "unsigned extension bundle '{}' rejected under host trust_policy='enforced'",
                manifest.extension.package
            ))),
            ExtensionTrustPolicy::Strict => {
                if is_remote {
                    Err(ServerError::Validation(format!(
                        "remote install of '{}' requires a trusted Ed25519 signature (key_id + signature)",
                        manifest.extension.package
                    )))
                } else if req.allow_unsigned {
                    Ok(VerifiedSignatureMeta::default())
                } else {
                    Err(ServerError::Validation(format!(
                        "unsigned local extension bundle '{}' rejected (sign with a trusted publisher key or pass --allow-unsigned)",
                        manifest.extension.package
                    )))
                }
            }
        }
    }

    fn persist_locked(&self, store: &ExtensionTrustStore) -> Result<()> {
        if let Some(parent) = self.trust_path.parent() {
            ensure_secure_dir(parent)?;
        }
        write_json_atomic(&self.trust_path, store)?;
        Ok(())
    }
}
