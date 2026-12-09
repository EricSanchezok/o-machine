// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Supply chain trust ring (`ExtensionTrustStore`, `TrustedKeyRecord`, `ExtensionTrustPolicy`),
//! detached bundle signatures (`BundleSignature`), canonical domain-separated signing payload
//! builders, and strict Ed25519 verification (`verify` feature) shared across `oms`, `sdk`, and `om`.

// Source: The Update Framework (TUF) Specification — https://theupdateframework.github.io/specification/latest/
// Derived: explicit registry/publisher key roles, monotonic registry sequence watermarks, and
// bounded index expiration prevent rollback, freeze, and cross-publisher substitution attacks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::Value;
use crate::id::{OFFICIAL_PUBLISHER, PackageId, is_valid_publisher_id};

/// Current schema version for `<data-dir>/extensions/trust.json`.
pub const EXTENSION_TRUST_STORE_SCHEMA_VERSION: u32 = 1;

/// Canonical Ed25519 key identifier matching `.github/workflows/release.yml` official releases.
pub const OFFICIAL_RELEASE_KEY_ID: &str = "omachine-release-v1";

/// Built-in Base64URL-no-pad 32-byte Ed25519 verifying key for official `omachine/*` GitHub
/// Releases (`v*` signed `registry.json`, extension bundles, and companion CLIs).
pub const OFFICIAL_RELEASE_PUBLIC_KEY: &str = "FvWsAaJvZYxxZpbFUtt4GlHlbIcRmzTC-D8JyJ54Fhk";

/// Current schema version for detached/embedded `SIGNATURE.json` bundle signatures.
pub const BUNDLE_SIGNATURE_SCHEMA_VERSION: u32 = 1;

/// Canonical filename for an optional embedded bundle signature inside a `.tar.gz` archive.
pub const BUNDLE_SIGNATURE_FILE: &str = "SIGNATURE.json";

/// Maximum ASCII length of a trusted Ed25519 key identifier (`1..=64`).
pub const MAX_TRUST_KEY_ID_LEN: usize = 64;

const DOMAIN_REGISTRY_V1: &str = "omachine-ext-registry-v1";
const DOMAIN_BUNDLE_V1: &str = "omachine-ext-bundle-v1";
const DOMAIN_CLI_V1: &str = "omachine-ext-cli-v1";

/// Host enforcement posture for extension cryptographic signatures (`OMACHINE_EXT_TRUST_POLICY`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionTrustPolicy {
    /// Fail-closed default: remote registry & URL installs require valid trusted Ed25519
    /// signatures; local unsigned `.tar.gz` blobs require explicit `allow_unsigned: true`.
    #[default]
    Strict,
    /// Hardened mode: unsigned bundles are rejected everywhere, including local `Blob` installs
    /// even when `allow_unsigned: true` is requested.
    Enforced,
}

impl ExtensionTrustPolicy {
    /// Canonical lowercase label matching `config.toml` and `OMACHINE_EXT_TRUST_POLICY`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Enforced => "enforced",
        }
    }

    /// Parses `"strict"` or `"enforced"` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "enforced" => Ok(Self::Enforced),
            other => Err(format!(
                "invalid extension trust_policy '{other}' (expected 'strict' or 'enforced')"
            )),
        }
    }
}

impl fmt::Display for ExtensionTrustPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authorization scope of a trusted Ed25519 verifying key in [`ExtensionTrustStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustedKeyRole {
    /// Key may sign extension bundles and companion CLIs for its authorized `publishers`.
    Publisher,
    /// Key may sign `registry.json` index envelopes (and optionally bundles if publishers listed).
    Registry,
}

impl TrustedKeyRole {
    /// Canonical lowercase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Publisher => "publisher",
            Self::Registry => "registry",
        }
    }
}

impl fmt::Display for TrustedKeyRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validates a trusted key identifier (`1..=64` ASCII `[a-zA-Z0-9._-]`, starts/ends alphanumeric).
#[must_use]
pub fn is_valid_trust_key_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TRUST_KEY_ID_LEN {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates that `raw` decodes as a 32-byte Base64URL-no-pad Ed25519 public key.
pub fn decode_ed25519_public_key_b64(raw: &str) -> Result<[u8; 32], String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw.trim())
        .map_err(|err| format!("invalid base64url Ed25519 public key: {err}"))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|v: Vec<u8>| {
        format!(
            "Ed25519 public key must be exactly 32 bytes (got {})",
            v.len()
        )
    })?;
    Ok(arr)
}

/// Validates that `raw` decodes as a 64-byte Base64URL-no-pad Ed25519 signature.
pub fn decode_ed25519_signature_b64(raw: &str) -> Result<[u8; 64], String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw.trim())
        .map_err(|err| format!("invalid base64url Ed25519 signature: {err}"))?;
    let arr: [u8; 64] = bytes.try_into().map_err(|v: Vec<u8>| {
        format!(
            "Ed25519 signature must be exactly 64 bytes (got {})",
            v.len()
        )
    })?;
    Ok(arr)
}

/// Single trusted Ed25519 public key entry persisted in `<data-dir>/extensions/trust.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedKeyRecord {
    /// Stable operator-visible key identifier (e.g. `"omachine-release-2026"`).
    pub key_id: String,
    /// Base64URL-no-pad encoded 32-byte Ed25519 verifying public key.
    pub public_key: String,
    /// Authorized publisher namespaces (`["*"]` permitted only for explicit operator wildcards).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub publishers: BTreeSet<String>,
    /// Key authorization role (`publisher` or `registry`).
    pub role: TrustedKeyRole,
    /// Timestamp when this key was added in Unix epoch milliseconds.
    #[serde(default)]
    pub added_at_ms: i64,
    /// Optional human-readable note identifying the key owner or rotation batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl TrustedKeyRecord {
    /// Validates `key_id`, `public_key` encoding, and authorized `publishers`.
    pub fn validate(&self) -> Result<(), String> {
        if !is_valid_trust_key_id(&self.key_id) {
            return Err(format!(
                "invalid trust key_id '{}' (expected 1..={MAX_TRUST_KEY_ID_LEN} ASCII [a-zA-Z0-9._-])",
                self.key_id
            ));
        }
        decode_ed25519_public_key_b64(&self.public_key)?;
        if self.role == TrustedKeyRole::Publisher && self.publishers.is_empty() {
            return Err(format!(
                "publisher key '{}' must authorize at least one publisher namespace",
                self.key_id
            ));
        }
        for pub_ns in &self.publishers {
            if pub_ns != "*" && !is_valid_publisher_id(pub_ns) {
                return Err(format!(
                    "invalid publisher namespace '{pub_ns}' on key '{}'",
                    self.key_id
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` when this key is authorized to sign artifacts for `publisher`.
    #[must_use]
    pub fn authorizes_publisher(&self, publisher: &str) -> bool {
        self.publishers.contains("*") || self.publishers.contains(publisher)
    }
}

/// Request payload for Control Plane `"ext.trust.add"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionTrustAddRequest {
    /// Stable unique key identifier.
    pub key_id: String,
    /// Base64URL-no-pad encoded 32-byte Ed25519 verifying public key.
    pub public_key: String,
    /// Authorized publisher namespaces (required for `Publisher`; optional for `Registry`).
    #[serde(default)]
    pub publishers: BTreeSet<String>,
    /// Key role (`publisher` default or `registry`).
    #[serde(default = "default_publisher_role")]
    pub role: TrustedKeyRole,
    /// Optional human-readable operator label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

const fn default_publisher_role() -> TrustedKeyRole {
    TrustedKeyRole::Publisher
}

/// Persisted host extension trust ring and per-registry monotonic sequence watermarks
/// (`<data-dir>/extensions/trust.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionTrustStore {
    /// Trust store schema version (must equal [`EXTENSION_TRUST_STORE_SCHEMA_VERSION`]).
    #[serde(default = "default_trust_store_schema_version")]
    pub schema_version: u32,
    /// Active trusted Ed25519 verifying keys.
    #[serde(default)]
    pub keys: Vec<TrustedKeyRecord>,
    /// Highest verified monotonic `sequence` observed per normalized registry URL (anti-rollback).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub registry_watermarks: BTreeMap<String, u64>,
}

const fn default_trust_store_schema_version() -> u32 {
    EXTENSION_TRUST_STORE_SCHEMA_VERSION
}

impl Default for ExtensionTrustStore {
    fn default() -> Self {
        Self {
            schema_version: EXTENSION_TRUST_STORE_SCHEMA_VERSION,
            keys: Vec::new(),
            registry_watermarks: BTreeMap::new(),
        }
    }
}

impl ExtensionTrustStore {
    /// Returns a trust store pre-seeded with O-Machine's built-in official release signing key
    /// ([`OFFICIAL_RELEASE_KEY_ID`]) authorized for [`OFFICIAL_PUBLISHER`] bundles and registries.
    #[must_use]
    pub fn with_official_release_key() -> Self {
        Self {
            schema_version: EXTENSION_TRUST_STORE_SCHEMA_VERSION,
            keys: vec![TrustedKeyRecord {
                key_id: OFFICIAL_RELEASE_KEY_ID.to_owned(),
                public_key: OFFICIAL_RELEASE_PUBLIC_KEY.to_owned(),
                publishers: BTreeSet::from([OFFICIAL_PUBLISHER.to_owned()]),
                role: TrustedKeyRole::Registry,
                added_at_ms: 0,
                label: Some("O-Machine Official Release Signing Key".to_owned()),
            }],
            registry_watermarks: BTreeMap::new(),
        }
    }

    /// Validates schema version, key syntax, and uniqueness of `key_id`.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EXTENSION_TRUST_STORE_SCHEMA_VERSION {
            return Err(format!(
                "unsupported trust.json schema_version {} (expected {EXTENSION_TRUST_STORE_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        let mut seen = BTreeSet::new();
        for key in &self.keys {
            key.validate()?;
            if !seen.insert(key.key_id.as_str()) {
                return Err(format!("duplicate trust key_id '{}'", key.key_id));
            }
        }
        Ok(())
    }

    /// Finds a trusted key by `key_id`.
    #[must_use]
    pub fn find_key(&self, key_id: &str) -> Option<&TrustedKeyRecord> {
        self.keys.iter().find(|k| k.key_id == key_id)
    }

    /// Inserts or replaces a trusted key record by `key_id`.
    pub fn upsert_key(&mut self, record: TrustedKeyRecord) -> Result<(), String> {
        record.validate()?;
        if let Some(existing) = self.keys.iter_mut().find(|k| k.key_id == record.key_id) {
            *existing = record;
        } else {
            self.keys.push(record);
            self.keys.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        }
        Ok(())
    }

    /// Removes a trusted key record by `key_id`, returning `true` if one existed.
    pub fn remove_key(&mut self, key_id: &str) -> bool {
        let before = self.keys.len();
        self.keys.retain(|k| k.key_id != key_id);
        self.keys.len() < before
    }

    /// Monotonically advances the anti-rollback sequence watermark for `registry_url`.
    ///
    /// Rejects empty/oversized URLs, `sequence == 0`, and any attempt to lower an already recorded
    /// watermark; returns `(watermark, changed)`.
    pub fn advance_registry_watermark(
        &mut self,
        registry_url: &str,
        sequence: u64,
    ) -> Result<(u64, bool), String> {
        let url = registry_url.trim();
        if url.is_empty() || url.len() > 2_048 {
            return Err("registry_url must be 1..=2048 non-empty characters".to_owned());
        }
        if sequence == 0 {
            return Err("registry sequence watermark must be >= 1".to_owned());
        }
        if let Some(&prev) = self.registry_watermarks.get(url) {
            if sequence < prev {
                return Err(format!(
                    "registry watermark rollback rejected for '{url}': sequence {sequence} < recorded {prev}"
                ));
            }
            if sequence == prev {
                return Ok((prev, false));
            }
        }
        self.registry_watermarks.insert(url.to_owned(), sequence);
        Ok((sequence, true))
    }
}

/// Embedded or detached cryptographic signature descriptor (`SIGNATURE.json`) for offline bundles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleSignature {
    /// Signature schema version (must equal [`BUNDLE_SIGNATURE_SCHEMA_VERSION`]).
    #[serde(default = "default_bundle_sig_schema_version")]
    pub schema_version: u32,
    /// Signed global package identifier (`<publisher>/<name>`).
    pub package: PackageId,
    /// Signed `SemVer` string matching `extension.toml`.
    pub version: String,
    /// Target platform (`<os>-<arch>` or `"any"` for platform-agnostic bundles).
    pub platform: String,
    /// Lowercase 64-hex SHA-256 of the `.tar.gz` archive (optional when embedded inside the archive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    /// Lowercase 64-hex SHA-256 of `extension.toml`.
    pub manifest_sha256: String,
    /// Trusted publisher `key_id` that produced `signature`.
    pub key_id: String,
    /// Base64URL-no-pad 64-byte Ed25519 signature.
    pub signature: String,
}

const fn default_bundle_sig_schema_version() -> u32 {
    BUNDLE_SIGNATURE_SCHEMA_VERSION
}

/// Builds the canonical domain-separated signing payload for a `.tar.gz` extension bundle.
#[must_use]
pub fn bundle_signing_payload(
    package: &PackageId,
    version: &str,
    platform: &str,
    archive_sha256: &str,
    manifest_sha256: &str,
) -> Vec<u8> {
    format!(
        "{DOMAIN_BUNDLE_V1}\npackage={package}\nversion={version}\nplatform={platform}\narchive_sha256={}\nmanifest_sha256={}\n",
        archive_sha256.to_ascii_lowercase(),
        manifest_sha256.to_ascii_lowercase()
    )
    .into_bytes()
}

/// Builds the canonical domain-separated signing payload for a standalone `om-<id>` companion CLI.
#[must_use]
pub fn cli_signing_payload(
    package: &PackageId,
    version: &str,
    platform: &str,
    cli_sha256: &str,
) -> Vec<u8> {
    format!(
        "{DOMAIN_CLI_V1}\npackage={package}\nversion={version}\nplatform={platform}\ncli_sha256={}\n",
        cli_sha256.to_ascii_lowercase()
    )
    .into_bytes()
}

/// Serializes any JSON [`Value`] with recursively lexicographically sorted object keys and zero
/// insignificant whitespace so Rust and Node.js (`scripts/build-extension-bundle.mjs`) produce
/// byte-for-byte identical canonical signing inputs.
#[must_use]
pub fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out.into_bytes()
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => out.push_str(&num.to_string()),
        Value::String(s) => {
            if let Ok(encoded) = serde_json::to_string(s) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (idx, key) in keys.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(key) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                if let Some(val) = map.get(key) {
                    write_canonical_json(val, out);
                }
            }
            out.push('}');
        }
    }
}

/// Builds the canonical domain-separated signing payload for a `registry.json` envelope.
///
/// Expects `unsigned_index_value` to be the serialized [`super::ExtensionRegistryIndex`] with its
/// `"signature"` field removed so signing and verification hash the exact unsigned envelope.
#[must_use]
pub fn registry_signing_payload(unsigned_index_value: &Value) -> Vec<u8> {
    let mut payload = Vec::with_capacity(DOMAIN_REGISTRY_V1.len() + 1 + 256);
    payload.extend_from_slice(DOMAIN_REGISTRY_V1.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(&canonical_json_bytes(unsigned_index_value));
    payload
}

/// Named inputs verified by [`verify_trusted_bundle_signature`], preventing positional hash swaps.
#[derive(Debug, Clone, Copy)]
pub struct BundleSignatureClaim<'a> {
    /// Global `<publisher>/<name>` package identifier.
    pub package: &'a PackageId,
    /// `SemVer` release string.
    pub version: &'a str,
    /// Target platform (`<os>-<arch>` or `"any"`).
    pub platform: &'a str,
    /// Lowercase 64-hex SHA-256 digest of the `.tar.gz` archive.
    pub archive_sha256: &'a str,
    /// Lowercase 64-hex SHA-256 digest of `extension.toml`.
    pub manifest_sha256: &'a str,
    /// Trusted publisher key identifier.
    pub key_id: &'a str,
    /// Base64URL-no-pad Ed25519 signature.
    pub signature: &'a str,
}

/// Named inputs verified by [`verify_trusted_registry_envelope`].
#[derive(Debug, Clone, Copy)]
pub struct RegistryEnvelopeClaim<'a> {
    /// Serialized `ExtensionRegistryIndex` JSON value with its `"signature"` field omitted.
    pub unsigned_index: &'a Value,
    /// Strictly monotonic registry sequence number.
    pub sequence: u64,
    /// Expiration timestamp in Unix epoch milliseconds (`0` = non-expiring).
    pub expires_at_ms: i64,
    /// Current wall-clock timestamp in Unix epoch milliseconds.
    pub now_ms: i64,
    /// Highest previously verified sequence number for this registry URL.
    pub min_sequence: u64,
    /// Trusted registry key identifier.
    pub key_id: &'a str,
    /// Base64URL-no-pad Ed25519 signature.
    pub signature: &'a str,
}

#[cfg(feature = "verify")]
mod crypto_verify {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};

    use super::{
        BundleSignatureClaim, ExtensionTrustStore, RegistryEnvelopeClaim, TrustedKeyRole,
        bundle_signing_payload, cli_signing_payload, decode_ed25519_public_key_b64,
        decode_ed25519_signature_b64, registry_signing_payload,
    };
    use crate::id::PackageId;

    /// Signs `payload` with a raw 32-byte Ed25519 secret key, returning Base64URL-no-pad signature.
    #[must_use]
    pub fn sign_ed25519_payload(secret_key_bytes: &[u8; 32], payload: &[u8]) -> String {
        let signing = SigningKey::from_bytes(secret_key_bytes);
        let sig = signing.sign(payload);
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    }

    /// Derives the Base64URL-no-pad 32-byte Ed25519 verifying public key from a 32-byte secret key.
    #[must_use]
    pub fn ed25519_public_key_b64(secret_key_bytes: &[u8; 32]) -> String {
        let signing = SigningKey::from_bytes(secret_key_bytes);
        URL_SAFE_NO_PAD.encode(signing.verifying_key().to_bytes())
    }

    /// Performs strict RFC 8032 Ed25519 signature verification (`verify_strict`) over `payload`.
    pub fn verify_ed25519_signature(
        public_key_b64: &str,
        payload: &[u8],
        signature_b64: &str,
    ) -> Result<(), String> {
        let pk_bytes = decode_ed25519_public_key_b64(public_key_b64)?;
        let sig_bytes = decode_ed25519_signature_b64(signature_b64)?;
        let verifying = VerifyingKey::from_bytes(&pk_bytes)
            .map_err(|err| format!("invalid Ed25519 verifying key: {err}"))?;
        let signature = Signature::from_bytes(&sig_bytes);
        verifying
            .verify_strict(payload, &signature)
            .map_err(|err| format!("Ed25519 signature verification failed: {err}"))
    }

    /// Verifies a bundle signature against `trust`, enforcing publisher authorization.
    pub fn verify_trusted_bundle_signature(
        trust: &ExtensionTrustStore,
        claim: &BundleSignatureClaim<'_>,
    ) -> Result<(), String> {
        let key = trust.find_key(claim.key_id).ok_or_else(|| {
            format!(
                "untrusted extension signing key '{}' for package '{}' (add with 'om ext trust add')",
                claim.key_id, claim.package
            )
        })?;
        if !key.authorizes_publisher(claim.package.publisher()) {
            return Err(format!(
                "signing key '{}' is not authorized for publisher '{}' (package '{}')",
                claim.key_id,
                claim.package.publisher(),
                claim.package
            ));
        }
        let payload = bundle_signing_payload(
            claim.package,
            claim.version,
            claim.platform,
            claim.archive_sha256,
            claim.manifest_sha256,
        );
        verify_ed25519_signature(&key.public_key, &payload, claim.signature)
    }

    /// Verifies a standalone companion CLI binary signature against `trust` for `package`.
    pub fn verify_trusted_cli_signature(
        trust: &ExtensionTrustStore,
        package: &PackageId,
        version: &str,
        platform: &str,
        cli_sha256: &str,
        key_id: &str,
        signature_b64: &str,
    ) -> Result<(), String> {
        let key = trust.find_key(key_id).ok_or_else(|| {
            format!(
                "untrusted companion CLI signing key '{key_id}' for package '{package}' (add with 'om ext trust add')"
            )
        })?;
        if !key.authorizes_publisher(package.publisher()) {
            return Err(format!(
                "signing key '{key_id}' is not authorized for publisher '{}' (companion CLI for '{package}')",
                package.publisher()
            ));
        }
        let payload = cli_signing_payload(package, version, platform, cli_sha256);
        verify_ed25519_signature(&key.public_key, &payload, signature_b64)
    }

    /// Verifies a `registry.json` envelope signature against a `TrustedKeyRole::Registry` key in
    /// `trust`, enforcing monotonic `sequence >= min_sequence` and `now_ms <= expires_at_ms`.
    pub fn verify_trusted_registry_envelope(
        trust: &ExtensionTrustStore,
        claim: &RegistryEnvelopeClaim<'_>,
    ) -> Result<(), String> {
        if claim.sequence < claim.min_sequence {
            return Err(format!(
                "registry rollback detected: index sequence {} is below trusted high-water mark {}",
                claim.sequence, claim.min_sequence
            ));
        }
        if claim.expires_at_ms > 0 && claim.now_ms > claim.expires_at_ms {
            return Err(format!(
                "registry freeze/expiry detected: index expired at {} ms (now {} ms)",
                claim.expires_at_ms, claim.now_ms
            ));
        }
        let key = trust.find_key(claim.key_id).ok_or_else(|| {
            format!(
                "untrusted registry signing key '{}' (add a registry key with 'om ext trust add --role registry')",
                claim.key_id
            )
        })?;
        if key.role != TrustedKeyRole::Registry {
            return Err(format!(
                "key '{}' has role '{}' and cannot sign registry.json (requires 'registry')",
                claim.key_id, key.role
            ));
        }
        let payload = registry_signing_payload(claim.unsigned_index);
        verify_ed25519_signature(&key.public_key, &payload, claim.signature)
    }
}

#[cfg(feature = "verify")]
pub use crypto_verify::{
    ed25519_public_key_b64, sign_ed25519_payload, verify_ed25519_signature,
    verify_trusted_bundle_signature, verify_trusted_cli_signature,
    verify_trusted_registry_envelope,
};
