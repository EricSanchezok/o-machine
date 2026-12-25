// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reference-counted, validated cross-boundary domain identifiers.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, de};

/// Canonical digest prefix shared by content-addressed files and trees.
pub const SHA256_DIGEST_PREFIX: &str = "sha256:";

/// Validates a canonical lowercase `"sha256:<64-hex>"` digest string.
#[must_use]
pub fn is_valid_sha256_digest(digest: &str) -> bool {
    let Some(hex) = digest.strip_prefix(SHA256_DIGEST_PREFIX) else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Validation failure when constructing or deserializing a domain identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    /// Identifier is empty or contains only whitespace characters.
    Empty,
    /// Identifier does not satisfy its canonical structural format.
    InvalidFormat(&'static str),
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("identifier must not be empty or whitespace-only"),
            Self::InvalidFormat(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for IdError {}

fn validate_non_empty(raw: &str) -> Result<(), IdError> {
    if raw.trim().is_empty() {
        Err(IdError::Empty)
    } else {
        Ok(())
    }
}

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(Arc<str>);

        impl $name {
            /// Creates a validated identifier backed by an atomically reference-counted slice.
            pub fn new(raw: impl AsRef<str>) -> Result<Self, IdError> {
                let s = raw.as_ref();
                validate_non_empty(s)?;
                Ok(Self(Arc::from(s)))
            }

            /// Returns the underlying string slice.
            #[inline]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), self.as_str())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            #[inline]
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Deref for $name {
            type Target = str;

            #[inline]
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            #[inline]
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                validate_non_empty(&value)?;
                Ok(Self(Arc::from(value)))
            }
        }

        impl TryFrom<Arc<str>> for $name {
            type Error = IdError;

            fn try_from(value: Arc<str>) -> Result<Self, Self::Error> {
                validate_non_empty(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for Arc<str> {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let cow = Cow::<'de, str>::deserialize(deserializer)?;
                validate_non_empty(&cow).map_err(de::Error::custom)?;
                Ok(Self(match cow {
                    Cow::Borrowed(s) => Arc::from(s),
                    Cow::Owned(s) => Arc::from(s),
                }))
            }
        }
    };
}

define_id!(
    /// Identity of an external surface, messaging account, peripheral trigger, remote node, or plugin.
    SourceId
);

impl SourceId {
    /// Extracts the canonical [`ExtensionId`] when this `SourceId` has the exact form `"ext:<id>"`.
    ///
    /// Returns `None` for non-extension sources (such as `"cli:*"` or `"node:*"`), sub-channels
    /// (`"ext:<id>:<subchannel>"`), or reserved/malformed extension identifiers.
    #[must_use]
    pub fn extension_id(&self) -> Option<ExtensionId> {
        let rest = self.0.strip_prefix("ext:")?;
        ExtensionId::new(rest).ok()
    }
}

define_id!(
    /// Content-addressed identifier of a binary asset stored in `BlobStore`.
    BlobId
);

#[cfg(feature = "verify")]
impl BlobId {
    /// Compute the canonical content address for upload and download verification.
    #[must_use]
    pub fn from_content(bytes: &[u8]) -> Self {
        use sha2::{Digest as _, Sha256};

        Self::from_sha256(Sha256::digest(bytes).into())
    }

    /// Construct the same address after hashing an incremental byte stream.
    #[must_use]
    pub fn from_sha256(digest: [u8; 32]) -> Self {
        use std::fmt::Write as _;
        let mut address = String::with_capacity(SHA256_DIGEST_PREFIX.len() + digest.len() * 2);
        address.push_str(SHA256_DIGEST_PREFIX);
        for byte in digest {
            let _ = write!(&mut address, "{byte:02x}");
        }
        Self(Arc::from(address))
    }
}

define_id!(
    /// Persistent identifier of a stateful specialist `Bot`.
    BotId
);

/// Canonical prefix of a self-certifying [`MachineId`] (`"om1_"` + 52 lowercase base32 chars).
pub const MACHINE_ID_PREFIX: &str = "om1_";
/// Exact character length of the unpadded RFC 4648 base32 body for a 256-bit digest.
pub const MACHINE_ID_BODY_LEN: usize = 52;

const BASE32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

fn decode_base32_256(body: &str) -> Result<[u8; 32], IdError> {
    let bytes = body.as_bytes();
    if bytes.len() != MACHINE_ID_BODY_LEN {
        return Err(IdError::InvalidFormat(
            "machine_id body must be exactly 52 lowercase RFC 4648 base32 characters [a-z2-7]",
        ));
    }
    let mut out = [0_u8; 32];
    let mut out_idx = 0_usize;
    let mut buffer: u32 = 0;
    let mut bits: u8 = 0;
    for &ch in bytes {
        let val = match ch {
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => 26 + (ch - b'2'),
            _ => {
                return Err(IdError::InvalidFormat(
                    "machine_id body must be exactly 52 lowercase RFC 4648 base32 characters [a-z2-7]",
                ));
            }
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[out_idx] = u8::try_from((buffer >> bits) & 0xff).unwrap_or(0);
            out_idx += 1;
        }
    }
    if out_idx != 32 || (buffer & 0x0f) != 0 {
        return Err(IdError::InvalidFormat(
            "machine_id body has non-canonical RFC 4648 base32 trailing padding bits",
        ));
    }
    Ok(out)
}

fn validate_machine_id(raw: &str) -> Result<(), IdError> {
    if raw.trim().is_empty() {
        return Err(IdError::Empty);
    }
    let Some(body) = raw.strip_prefix(MACHINE_ID_PREFIX) else {
        return Err(IdError::InvalidFormat(
            "machine_id must start with 'om1_' followed by 52 lowercase base32 characters",
        ));
    };
    let _ = decode_base32_256(body)?;
    Ok(())
}

/// Cryptographic, immutable self-certifying identifier of an O-Machine instance (`om1_<52-base32>`).
///
/// Derived deterministically from the SHA-256 digest of the machine's canonical Ed25519
/// `Inception` event; survives hot-key rotations, server migrations, and domain/endpoint changes.
#[repr(transparent)]
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct MachineId(Arc<str>);

impl MachineId {
    /// Validates and constructs a [`MachineId`].
    pub fn new(raw: impl AsRef<str>) -> Result<Self, IdError> {
        let s = raw.as_ref();
        validate_machine_id(s)?;
        Ok(Self(Arc::from(s)))
    }

    /// Deterministically encodes a 32-byte SHA-256 inception digest as `om1_<52-lowercase-base32>`.
    #[must_use]
    pub fn from_sha256_bytes(digest: &[u8; 32]) -> Self {
        let mut out = String::with_capacity(MACHINE_ID_PREFIX.len() + MACHINE_ID_BODY_LEN);
        out.push_str(MACHINE_ID_PREFIX);
        let mut buffer: u32 = 0;
        let mut bits: u8 = 0;
        for &byte in digest {
            buffer = (buffer << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                let idx = usize::try_from((buffer >> bits) & 0x1f).unwrap_or(0);
                out.push(char::from(BASE32_LOWER[idx]));
            }
        }
        if bits > 0 {
            let idx = usize::try_from((buffer << (5 - bits)) & 0x1f).unwrap_or(0);
            out.push(char::from(BASE32_LOWER[idx]));
        }
        Self(Arc::from(out))
    }

    /// Decodes this validated [`MachineId`] back into its canonical 32-byte SHA-256 inception digest.
    ///
    /// Exact inverse of [`MachineId::from_sha256_bytes`].
    #[must_use]
    pub fn to_sha256_bytes(&self) -> [u8; 32] {
        self.0
            .strip_prefix(MACHINE_ID_PREFIX)
            .and_then(|body| decode_base32_256(body).ok())
            .unwrap_or([0_u8; 32])
    }

    /// Returns the underlying string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MachineId({:?})", self.as_str())
    }
}

impl fmt::Display for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for MachineId {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for MachineId {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Borrow<str> for MachineId {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for MachineId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for MachineId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_machine_id(&value)?;
        Ok(Self(Arc::from(value)))
    }
}

impl TryFrom<Arc<str>> for MachineId {
    type Error = IdError;

    fn try_from(value: Arc<str>) -> Result<Self, Self::Error> {
        validate_machine_id(&value)?;
        Ok(Self(value))
    }
}

impl From<MachineId> for Arc<str> {
    fn from(id: MachineId) -> Self {
        id.0
    }
}

impl<'de> Deserialize<'de> for MachineId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        validate_machine_id(&cow).map_err(de::Error::custom)?;
        Ok(Self(match cow {
            Cow::Borrowed(s) => Arc::from(s),
            Cow::Owned(s) => Arc::from(s),
        }))
    }
}

/// Validated canonical kebab-case identifier of an out-of-process extension (`1..=30` lowercase
/// ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`, no `--`, non-reserved).
///
/// Acts as the single authoritative source of truth for deriving an extension's `SourceId`
/// (`ext:<id>`), `StateStore`/`StaticSlot` prefix (`ext:<id>:`), `SecretStore` namespace (`<id>`),
/// companion CLI filename (`om-<id>`), and daemon binary name (`oms-ext-<id>`).
#[repr(transparent)]
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ExtensionId(Arc<str>);

fn validate_extension_id_str(raw: &str) -> Result<(), IdError> {
    if raw.trim().is_empty() {
        return Err(IdError::Empty);
    }
    if crate::permissions::is_reserved_extension_id(raw) {
        return Err(IdError::InvalidFormat(
            "extension_id collides with a reserved kernel, CLI, or system identifier",
        ));
    }
    if !crate::permissions::is_valid_extension_id(raw) {
        return Err(IdError::InvalidFormat(
            "extension_id must be 1..=30 lowercase ASCII [a-z0-9-] (start with [a-z], end with [a-z0-9], no '--' or '_')",
        ));
    }
    Ok(())
}

impl ExtensionId {
    /// Creates a validated [`ExtensionId`] backed by an atomically reference-counted slice.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, IdError> {
        let s = raw.as_ref();
        validate_extension_id_str(s)?;
        Ok(Self(Arc::from(s)))
    }

    /// Returns the canonical lowercase kebab-case extension identifier string.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Derives the authoritative [`SourceId`] bound to this extension (`"ext:<id>"`).
    #[must_use]
    pub fn source_id(&self) -> SourceId {
        SourceId(Arc::from(format!("ext:{}", self.0)))
    }

    /// Returns `true` when `source_id` equals `"ext:<id>"` or a non-empty sub-channel
    /// `"ext:<id>:<subchannel>"` owned by this extension (for multi-chat IM bridges).
    #[must_use]
    pub fn owns_source_id(&self, source_id: &SourceId) -> bool {
        let s = source_id.as_str();
        let Some(rest) = s.strip_prefix("ext:") else {
            return false;
        };
        let Some(after_id) = rest.strip_prefix(self.as_str()) else {
            return false;
        };
        after_id.is_empty()
            || after_id
                .strip_prefix(':')
                .is_some_and(|sub| !sub.is_empty())
    }

    /// Derives the `StateStore` isolation key prefix (`"ext:<id>:"`).
    #[must_use]
    pub fn state_prefix(&self) -> String {
        format!("ext:{}:", self.0)
    }

    /// Derives the `StaticSlot` isolation key prefix (`"ext:<id>:"`).
    #[must_use]
    pub fn slot_prefix(&self) -> String {
        format!("ext:{}:", self.0)
    }

    /// Derives the `Bot.labels` ownership key prefix (`"ext:<id>:"`).
    #[must_use]
    pub fn label_prefix(&self) -> String {
        format!("ext:{}:", self.0)
    }

    /// Returns the host `SecretStore` namespace (`"<id>"`).
    #[inline]
    #[must_use]
    pub fn secret_namespace(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExtensionId({:?})", self.as_str())
    }
}

impl fmt::Display for ExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ExtensionId {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for ExtensionId {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Borrow<str> for ExtensionId {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for ExtensionId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for ExtensionId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_extension_id_str(&value)?;
        Ok(Self(Arc::from(value)))
    }
}

impl TryFrom<Arc<str>> for ExtensionId {
    type Error = IdError;

    fn try_from(value: Arc<str>) -> Result<Self, Self::Error> {
        validate_extension_id_str(&value)?;
        Ok(Self(value))
    }
}

impl From<ExtensionId> for Arc<str> {
    fn from(id: ExtensionId) -> Self {
        id.0
    }
}

impl<'de> Deserialize<'de> for ExtensionId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        validate_extension_id_str(&cow).map_err(de::Error::custom)?;
        Ok(Self(match cow {
            Cow::Borrowed(s) => Arc::from(s),
            Cow::Owned(s) => Arc::from(s),
        }))
    }
}

/// Official first-party publisher namespace (`"omachine"`).
///
/// Packages published under `"omachine/<name>"` derive the short local mount ID `"<name>"` by
/// default, whereas third-party packages `"<publisher>/<name>"` default to `"<publisher>-<name>"`
/// (or an explicit `--as <id>` mount ID).
pub const OFFICIAL_PUBLISHER: &str = "omachine";

/// Maximum ASCII length of a [`PackageId`] publisher segment (`1..=30`).
pub const MAX_PUBLISHER_ID_LEN: usize = 30;

/// Returns `true` when `publisher` is a valid global extension publisher identifier
/// (`1..=30` lowercase ASCII `[a-z0-9-]`, starting with `[a-z]`, ending with `[a-z0-9]`, no `--`).
#[inline]
#[must_use]
pub fn is_valid_publisher_id(publisher: &str) -> bool {
    let bytes = publisher.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PUBLISHER_ID_LEN {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    if publisher.contains("--") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn validate_package_id_str(raw: &str) -> Result<(), IdError> {
    if raw.trim().is_empty() {
        return Err(IdError::Empty);
    }
    if raw.trim() != raw {
        return Err(IdError::InvalidFormat(
            "package_id must not contain leading or trailing whitespace",
        ));
    }
    let Some((publisher, name)) = raw.split_once('/') else {
        return Err(IdError::InvalidFormat(
            "package_id must have canonical form '<publisher>/<name>' (e.g. 'omachine/realtime')",
        ));
    };
    if name.contains('/') {
        return Err(IdError::InvalidFormat(
            "package_id must contain exactly one '/' separating '<publisher>/<name>'",
        ));
    }
    if !is_valid_publisher_id(publisher) {
        return Err(IdError::InvalidFormat(
            "package_id publisher must be 1..=30 lowercase ASCII [a-z0-9-] starting with [a-z] and without '--'",
        ));
    }
    if !crate::permissions::is_valid_extension_id(name) {
        return Err(IdError::InvalidFormat(
            "package_id name must be a valid non-reserved ExtensionId (1..=30 lowercase [a-z0-9-])",
        ));
    }
    Ok(())
}

/// Global publisher-scoped extension package identifier (`"<publisher>/<name>"`, e.g.
/// `"omachine/workspace"`, `"acme/slack-bridge"`).
///
/// Decouples global ecosystem identity (used in `extension.toml`, `registry.json`, Ed25519 signing
/// payloads, and `extensions.lock`) from the host-local flat mount [`ExtensionId`] (`1..=30`
/// `[a-z0-9-]`, required by 64-char LLM wire tool names, `SourceId`, `StateStore`, and `om-<id>`).
#[repr(transparent)]
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct PackageId(Arc<str>);

impl PackageId {
    /// Validates and constructs a canonical `<publisher>/<name>` [`PackageId`].
    pub fn new(raw: impl AsRef<str>) -> Result<Self, IdError> {
        let s = raw.as_ref();
        validate_package_id_str(s)?;
        Ok(Self(Arc::from(s)))
    }

    /// Parses `<publisher>/<name>`, or expands bare `<name>` shorthand into `omachine/<name>`.
    pub fn parse_or_official_shorthand(raw: &str) -> Result<Self, IdError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(IdError::Empty);
        }
        if trimmed.contains('/') {
            Self::new(trimmed)
        } else {
            Self::new(format!("{OFFICIAL_PUBLISHER}/{trimmed}"))
        }
    }

    /// Returns the underlying `"<publisher>/<name>"` slice.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the `<publisher>` segment.
    #[inline]
    #[must_use]
    pub fn publisher(&self) -> &str {
        self.0.split_once('/').map_or("", |(p, _)| p)
    }

    /// Returns the `<name>` segment.
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.split_once('/').map_or("", |(_, n)| n)
    }

    /// Returns `true` when this package belongs to the official [`OFFICIAL_PUBLISHER`] namespace.
    #[inline]
    #[must_use]
    pub fn is_official(&self) -> bool {
        self.publisher() == OFFICIAL_PUBLISHER
    }

    /// Derives the default host-local mount [`ExtensionId`]:
    /// - `omachine/<name>` -> `<name>`
    /// - `<publisher>/<name>` -> `<publisher>-<name>` (errors when exceeding 30 chars, instructing `--as <id>`).
    pub fn default_extension_id(&self) -> Result<ExtensionId, String> {
        if self.is_official() {
            ExtensionId::new(self.name())
                .map_err(|err| format!("failed to derive extension id for '{}': {err}", self.0))
        } else {
            let combined = format!("{}-{}", self.publisher(), self.name());
            ExtensionId::new(&combined).map_err(|_| {
                format!(
                    "default local mount id '{combined}' for package '{}' exceeds 30 characters or is reserved; pass an explicit mount id via --as <id>",
                    self.0
                )
            })
        }
    }
}

impl fmt::Debug for PackageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PackageId({:?})", self.as_str())
    }
}

impl fmt::Display for PackageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for PackageId {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for PackageId {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Borrow<str> for PackageId {
    #[inline]
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for PackageId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for PackageId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_package_id_str(&value)?;
        Ok(Self(Arc::from(value)))
    }
}

impl From<PackageId> for Arc<str> {
    fn from(id: PackageId) -> Self {
        id.0
    }
}

impl<'de> Deserialize<'de> for PackageId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        validate_package_id_str(&cow).map_err(de::Error::custom)?;
        Ok(Self(match cow {
            Cow::Borrowed(s) => Arc::from(s),
            Cow::Owned(s) => Arc::from(s),
        }))
    }
}
