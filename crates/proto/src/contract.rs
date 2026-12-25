// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Versioned `SemVer` and inter-extension contract primitives (`SemVer`, `ContractVersion`,
//! `InterfaceContract`, `SignalContract`, `ContractId`, `InterfaceFilter`, and `ExtensionFeature`).
//!
//! Single source of truth shared across manifests (`extension.toml`), registries (`registry.json`),
//! `WS /v1/extension` handshakes, Control Plane `control.list` / `ext.list`, Signal Bus `signal.list`,
//! dependency resolution (`ExtensionDependencyGraph`), and lockfiles (`extensions.lock`).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::permissions::is_valid_control_interface;

/// Maximum ASCII byte length of a [`SignalContract`] family name (e.g. `"realtime.session"`).
pub const MAX_SIGNAL_CONTRACT_FAMILY_LEN: usize = 64;

/// Maximum number of [`InterfaceRequirement`] entries permitted on a single consumer (e.g. a `Skill`).
pub const MAX_INTERFACE_REQUIREMENTS: usize = 32;

/// Maximum number of unqualified operation names listed in a single [`InterfaceRequirement`].
pub const MAX_REQUIREMENT_OPERATIONS: usize = 64;

/// Parsed `SemVer 2.0.0` version (`major.minor.patch[-pre][+build]`) with canonical precedence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SemVer {
    /// Major release component (`X.y.z`).
    pub major: u64,
    /// Minor release component (`x.Y.z`).
    pub minor: u64,
    /// Patch release component (`x.y.Z`).
    pub patch: u64,
    /// Optional dot-separated pre-release identifiers (`-alpha.1`); lower precedence than release.
    pub pre: Vec<String>,
    /// Optional build metadata (`+sha.abc`); ignored in precedence ordering per `SemVer` 2.0.0.
    pub build: Option<String>,
}

impl SemVer {
    /// Parses a strict `SemVer 2.0.0` string (e.g. `"0.1.0"`, `"1.2.3-rc.1+build.4"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed != raw {
            return Err("version must be a non-empty trimmed SemVer string".to_owned());
        }
        let (main_and_pre, build) = match trimmed.split_once('+') {
            Some((left, right)) => {
                if right.is_empty()
                    || !right
                        .split('.')
                        .all(|seg| !seg.is_empty() && seg.bytes().all(is_semver_ident_byte))
                {
                    return Err(format!("invalid SemVer build metadata in '{raw}'"));
                }
                (left, Some(right.to_owned()))
            }
            None => (trimmed, None),
        };
        let (core, pre) = match main_and_pre.split_once('-') {
            Some((left, right)) => {
                if right.is_empty() {
                    return Err(format!("invalid empty SemVer pre-release in '{raw}'"));
                }
                let mut idents = Vec::new();
                for seg in right.split('.') {
                    if seg.is_empty() || !seg.bytes().all(is_semver_ident_byte) {
                        return Err(format!(
                            "invalid SemVer pre-release segment '{seg}' in '{raw}'"
                        ));
                    }
                    if seg.len() > 1
                        && seg.bytes().all(|b| b.is_ascii_digit())
                        && seg.starts_with('0')
                    {
                        return Err(format!(
                            "numeric SemVer pre-release segment '{seg}' must not have leading zeros"
                        ));
                    }
                    idents.push(seg.to_owned());
                }
                (left, idents)
            }
            None => (main_and_pre, Vec::new()),
        };

        let mut parts = core.split('.');
        let major_s = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer '{raw}' (expected major.minor.patch)"))?;
        let minor_s = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer '{raw}' (expected major.minor.patch)"))?;
        let patch_s = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer '{raw}' (expected major.minor.patch)"))?;
        if parts.next().is_some() {
            return Err(format!(
                "invalid SemVer '{raw}' (expected exactly 3 numeric components major.minor.patch)"
            ));
        }

        let major = parse_semver_num(major_s, raw)?;
        let minor = parse_semver_num(minor_s, raw)?;
        let patch = parse_semver_num(patch_s, raw)?;

        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }
}

const fn is_semver_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn parse_semver_num(segment: &str, full: &str) -> Result<u64, String> {
    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid numeric component '{segment}' in SemVer '{full}'"
        ));
    }
    if segment.len() > 1 && segment.starts_with('0') {
        return Err(format!(
            "numeric component '{segment}' in SemVer '{full}' must not have leading zeros"
        ));
    }
    segment
        .parse::<u64>()
        .map_err(|_| format!("numeric component '{segment}' overflows u64 in SemVer '{full}'"))
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| compare_prerelease(&self.pre, &other.pre))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &[String], b: &[String]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (sa, sb) in a.iter().zip(b.iter()) {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.len().cmp(&b.len())
        }
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

impl FromStr for SemVer {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Compares two version strings with a strict total order: valid [`SemVer`] versions compare by
/// `SemVer` 2.0 precedence and always rank above non-`SemVer` strings, while two non-`SemVer`
/// strings compare lexicographically.
#[must_use]
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    match (SemVer::parse(a), SemVer::parse(b)) {
        (Ok(va), Ok(vb)) => va.cmp(&vb),
        (Ok(_), Err(_)) => Ordering::Greater,
        (Err(_), Ok(_)) => Ordering::Less,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// Major.Minor compatibility version attached to an [`InterfaceContract`] or [`SignalContract`].
///
/// Compatibility law: provider `P(maj, min)` satisfies consumer requirement `R(req_maj, req_min)`
/// iff `maj == req_maj && min >= req_min`.
// Source: WebAssembly Component Model / WIT Versioning — https://component-model.bytecodealliance.org/design/wit.html
// Derived: explicit major.minor contract compatibility without ambiguous caret ranges or implicit patch coupling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractVersion {
    /// Breaking contract major version (`>= 1` for stable contracts, `0` permitted during drafts).
    pub major: u32,
    /// Backwards-compatible additive minor version.
    pub minor: u32,
}

impl ContractVersion {
    /// Constructs a [`ContractVersion`].
    #[inline]
    #[must_use]
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Parses `"<major>.<minor>"` with strict non-padded decimal digits.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed != raw {
            return Err("contract version must be non-empty trimmed '<major>.<minor>'".to_owned());
        }
        let Some((maj_s, min_s)) = trimmed.split_once('.') else {
            return Err(format!(
                "invalid contract version '{raw}' (expected '<major>.<minor>', e.g. '1.0')"
            ));
        };
        if min_s.contains('.') {
            return Err(format!(
                "invalid contract version '{raw}' (expected '<major>.<minor>', without patch)"
            ));
        }
        let major = parse_contract_u32(maj_s, raw)?;
        let minor = parse_contract_u32(min_s, raw)?;
        Ok(Self { major, minor })
    }

    /// Returns `true` when `self` (a provider version) satisfies `required` (a consumer requirement).
    #[inline]
    #[must_use]
    pub const fn satisfies(self, required: Self) -> bool {
        self.major == required.major && self.minor >= required.minor
    }
}

fn parse_contract_u32(segment: &str, full: &str) -> Result<u32, String> {
    if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid numeric segment '{segment}' in contract version '{full}'"
        ));
    }
    if segment.len() > 1 && segment.starts_with('0') {
        return Err(format!(
            "contract version segment '{segment}' in '{full}' must not have leading zeros"
        ));
    }
    segment
        .parse::<u32>()
        .map_err(|_| format!("contract version segment '{segment}' overflows u32 in '{full}'"))
}

impl fmt::Display for ContractVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for ContractVersion {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for ContractVersion {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ContractVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&cow).map_err(de::Error::custom)
    }
}

/// Versioned Control Plane interface contract (`"<name>@<major>.<minor>"`, e.g. `"realtime@1.0"`).
///
/// Decouples protocol interface identity and compatibility from host-assigned instance routing
/// namespaces (e.g. `workspace-gpu` still implements `"workspace@1.0"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InterfaceContract {
    name: String,
    version: ContractVersion,
}

impl InterfaceContract {
    /// Constructs a validated [`InterfaceContract`] from `name` and `version`.
    pub fn new(name: impl Into<String>, version: ContractVersion) -> Result<Self, String> {
        let name = name.into();
        if !is_valid_control_interface(&name) {
            return Err(format!(
                "invalid interface contract name '{name}' (expected 1..=30 lowercase ASCII [a-z0-9-] without '--')"
            ));
        }
        Ok(Self { name, version })
    }

    /// Parses `"<name>@<major>.<minor>"` (e.g. `"realtime@1.0"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed != raw {
            return Err(format!(
                "interface contract '{raw}' must not have leading or trailing whitespace"
            ));
        }
        let Some((name, ver_s)) = trimmed.split_once('@') else {
            return Err(format!(
                "invalid interface contract '{raw}' (expected '<interface>@<major>.<minor>', e.g. 'realtime@1.0')"
            ));
        };
        let version = ContractVersion::parse(ver_s)?;
        Self::new(name, version)
    }

    /// Returns the interface family name (e.g. `"realtime"`).
    #[inline]
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the contract [`ContractVersion`].
    #[inline]
    #[must_use]
    pub const fn version(&self) -> ContractVersion {
        self.version
    }

    /// Returns `true` when `self` (provider) satisfies `required` (consumer).
    #[inline]
    #[must_use]
    pub fn satisfies(&self, required: &Self) -> bool {
        self.name == required.name && self.version.satisfies(required.version)
    }
}

impl fmt::Display for InterfaceContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

impl FromStr for InterfaceContract {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for InterfaceContract {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for InterfaceContract {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&cow).map_err(de::Error::custom)
    }
}

/// Consumer-side prerequisite matching a mounted capability group by compatible [`InterfaceContract`]
/// and unqualified operation names.
///
/// Requirements narrow visibility only; matching operations never grant access beyond actor policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterfaceRequirement {
    /// Required provider interface and minimum compatible `major.minor` version.
    pub interface: InterfaceContract,
    /// Unqualified capability operation names expected together from one compatible group.
    pub operations: Vec<String>,
}

/// Returns `true` when `family` is a valid dot-separated [`SignalContract`] family identifier
/// (`1..=64` ASCII `[a-z0-9.-]`, each segment starting with `[a-z]` and ending with `[a-z0-9]`,
/// containing no `".."` or `"--"`).
#[must_use]
pub fn is_valid_signal_contract_family(family: &str) -> bool {
    if family.is_empty()
        || family.len() > MAX_SIGNAL_CONTRACT_FAMILY_LEN
        || family.contains("..")
        || family.contains("--")
    {
        return false;
    }
    family.split('.').all(|seg| {
        let bytes = seg.as_bytes();
        if bytes.is_empty() || !bytes[0].is_ascii_lowercase() {
            return false;
        }
        let last = bytes[bytes.len() - 1];
        if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
            return false;
        }
        bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    })
}

/// Versioned custom Signal Bus schema contract (`"signal:<family>@<major>.<minor>"`,
/// e.g. `"signal:realtime.session@1.0"`).
///
/// Decouples signal schema discovery and compatibility from host-assigned instance signal prefixes
/// (e.g. `realtime-v2.session.started` still declares `"signal:realtime.session@1.0"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SignalContract {
    family: String,
    version: ContractVersion,
}

impl SignalContract {
    /// Canonical serialization prefix identifying a signal contract (`"signal:"`).
    pub const PREFIX: &'static str = "signal:";

    /// Constructs a validated [`SignalContract`] from `family` and `version`.
    pub fn new(family: impl Into<String>, version: ContractVersion) -> Result<Self, String> {
        let family = family.into();
        if !is_valid_signal_contract_family(&family) {
            return Err(format!(
                "invalid signal contract family '{family}' (expected 1..={MAX_SIGNAL_CONTRACT_FAMILY_LEN} dot-separated lowercase [a-z0-9-] segments)"
            ));
        }
        Ok(Self { family, version })
    }

    /// Parses `"signal:<family>@<major>.<minor>"` (e.g. `"signal:realtime.session@1.0"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed != raw {
            return Err(format!(
                "signal contract '{raw}' must not have leading or trailing whitespace"
            ));
        }
        let Some(rest) = trimmed.strip_prefix(Self::PREFIX) else {
            return Err(format!(
                "invalid signal contract '{raw}' (expected 'signal:<family>@<major>.<minor>')"
            ));
        };
        let Some((family, ver_s)) = rest.split_once('@') else {
            return Err(format!(
                "invalid signal contract '{raw}' (expected 'signal:<family>@<major>.<minor>')"
            ));
        };
        let version = ContractVersion::parse(ver_s)?;
        Self::new(family, version)
    }

    /// Returns the signal family identifier (e.g. `"realtime.session"`).
    #[inline]
    #[must_use]
    pub fn family(&self) -> &str {
        &self.family
    }

    /// Returns the contract [`ContractVersion`].
    #[inline]
    #[must_use]
    pub const fn version(&self) -> ContractVersion {
        self.version
    }

    /// Returns `true` when `self` (provider) satisfies `required` (consumer).
    #[inline]
    #[must_use]
    pub fn satisfies(&self, required: &Self) -> bool {
        self.family == required.family && self.version.satisfies(required.version)
    }
}

impl fmt::Display for SignalContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}@{}", Self::PREFIX, self.family, self.version)
    }
}

impl FromStr for SignalContract {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for SignalContract {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SignalContract {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&cow).map_err(de::Error::custom)
    }
}

/// Unified inter-extension contract identifier declared in `[contracts].{provides, requires, optional}`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractId {
    /// Control Plane RPC interface contract (`"<interface>@<major>.<minor>"`).
    Interface(InterfaceContract),
    /// Signal Bus custom event schema contract (`"signal:<family>@<major>.<minor>"`).
    Signal(SignalContract),
}

impl ContractId {
    /// Parses either `"signal:<family>@<major>.<minor>"` or `"<interface>@<major>.<minor>"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.starts_with(SignalContract::PREFIX) {
            SignalContract::parse(raw).map(Self::Signal)
        } else {
            InterfaceContract::parse(raw).map(Self::Interface)
        }
    }

    /// Returns `true` when `self` (provider) satisfies `required` (consumer).
    #[inline]
    #[must_use]
    pub fn satisfies(&self, required: &Self) -> bool {
        match (self, required) {
            (Self::Interface(p), Self::Interface(r)) => p.satisfies(r),
            (Self::Signal(p), Self::Signal(r)) => p.satisfies(r),
            _ => false,
        }
    }

    /// Returns the inner [`InterfaceContract`] if this is a Control interface contract.
    #[inline]
    #[must_use]
    pub const fn as_interface(&self) -> Option<&InterfaceContract> {
        match self {
            Self::Interface(iface) => Some(iface),
            Self::Signal(_) => None,
        }
    }

    /// Returns the inner [`SignalContract`] if this is a Signal schema contract.
    #[inline]
    #[must_use]
    pub const fn as_signal(&self) -> Option<&SignalContract> {
        match self {
            Self::Signal(sig) => Some(sig),
            Self::Interface(_) => None,
        }
    }
}

impl From<InterfaceContract> for ContractId {
    fn from(value: InterfaceContract) -> Self {
        Self::Interface(value)
    }
}

impl From<SignalContract> for ContractId {
    fn from(value: SignalContract) -> Self {
        Self::Signal(value)
    }
}

impl fmt::Display for ContractId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interface(iface) => iface.fmt(f),
            Self::Signal(sig) => sig.fmt(f),
        }
    }
}

impl FromStr for ContractId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for ContractId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ContractId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let cow = Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&cow).map_err(de::Error::custom)
    }
}

/// Flexible discovery filter accepted by `"ext.list"` (`interface`) and CLI `--interface`:
/// - `"realtime"` — matches any version of `"realtime"`
/// - `"realtime@1"` — matches any minor version of `"realtime"` major `1`
/// - `"realtime@1.2"` — matches `"realtime"` satisfying `major == 1 && minor >= 2`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterfaceFilter {
    /// Matches any version of `name`.
    AnyVersion(String),
    /// Matches any minor version of `(name, major)`.
    Major { name: String, major: u32 },
    /// Matches any provider satisfying `contract` (`major == req.major && minor >= req.minor`).
    Minimum(InterfaceContract),
}

impl InterfaceFilter {
    /// Parses `"<name>"`, `"<name>@<major>"`, or `"<name>@<major>.<minor>"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed != raw {
            return Err("interface filter must be non-empty and trimmed".to_owned());
        }
        match trimmed.split_once('@') {
            None => {
                if !is_valid_control_interface(trimmed) {
                    return Err(format!(
                        "invalid interface filter '{raw}' (expected '<interface>[@<major>[.<minor>]]')"
                    ));
                }
                Ok(Self::AnyVersion(trimmed.to_owned()))
            }
            Some((name, ver)) => {
                if !is_valid_control_interface(name) {
                    return Err(format!("invalid interface name '{name}' in filter '{raw}'"));
                }
                if ver.contains('.') {
                    let version = ContractVersion::parse(ver)?;
                    Ok(Self::Minimum(InterfaceContract::new(name, version)?))
                } else {
                    let major = parse_contract_u32(ver, raw)?;
                    Ok(Self::Major {
                        name: name.to_owned(),
                        major,
                    })
                }
            }
        }
    }

    /// Returns `true` when `candidate` satisfies this filter.
    #[must_use]
    pub fn matches(&self, candidate: &InterfaceContract) -> bool {
        match self {
            Self::AnyVersion(name) => candidate.name() == name,
            Self::Major { name, major } => {
                candidate.name() == name && candidate.version().major == *major
            }
            Self::Minimum(req) => candidate.satisfies(req),
        }
    }
}

/// Flexible discovery filter accepted by `"signal.list"` (`contract`) and CLI `--contract`:
/// - `"signal:realtime.session"` — matches any version of `"realtime.session"`
/// - `"signal:realtime.session@1"` — matches any minor version of `"realtime.session"` major `1`
/// - `"signal:realtime.session@1.2"` — matches `"realtime.session"` satisfying `major == 1 && minor >= 2`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalContractFilter {
    /// Matches any version of `family`.
    AnyVersion(String),
    /// Matches any minor version of `(family, major)`.
    Major { family: String, major: u32 },
    /// Matches any signal satisfying `contract` (`major == req.major && minor >= req.minor`).
    Minimum(SignalContract),
}

impl SignalContractFilter {
    /// Parses `"signal:<family>"`, `"signal:<family>@<major>"`, or `"signal:<family>@<major>.<minor>"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed != raw {
            return Err("signal contract filter must be non-empty and trimmed".to_owned());
        }
        let Some(rest) = trimmed.strip_prefix(SignalContract::PREFIX) else {
            return Err(format!(
                "invalid signal contract filter '{raw}' (expected 'signal:<family>[@<major>[.<minor>]]')"
            ));
        };
        match rest.split_once('@') {
            None => {
                if !is_valid_signal_contract_family(rest) {
                    return Err(format!(
                        "invalid signal contract family '{rest}' in filter '{raw}'"
                    ));
                }
                Ok(Self::AnyVersion(rest.to_owned()))
            }
            Some((family, ver)) => {
                if !is_valid_signal_contract_family(family) {
                    return Err(format!(
                        "invalid signal contract family '{family}' in filter '{raw}'"
                    ));
                }
                if ver.contains('.') {
                    let version = ContractVersion::parse(ver)?;
                    Ok(Self::Minimum(SignalContract::new(family, version)?))
                } else {
                    let major = parse_contract_u32(ver, raw)?;
                    Ok(Self::Major {
                        family: family.to_owned(),
                        major,
                    })
                }
            }
        }
    }

    /// Returns `true` when `candidate` satisfies this filter.
    #[must_use]
    pub fn matches(&self, candidate: &SignalContract) -> bool {
        match self {
            Self::AnyVersion(family) => candidate.family() == family,
            Self::Major { family, major } => {
                candidate.family() == family && candidate.version().major == *major
            }
            Self::Minimum(req) => candidate.satisfies(req),
        }
    }
}

/// Optional additive Extension Plane features negotiated during the `WS /v1/extension` handshake
/// and declarable in `extension.toml` `[extension].required_features`.
///
/// Wire frames transport feature names as lowercase `snake_case` strings so future hosts and
/// extensions ignore unknown optional features cleanly while still failing closed on unsatisfied
/// `required_features`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionFeature {
    /// Versioned Control Plane interface reflection (`ControlServiceSpec.interface: InterfaceContract`)
    /// and `control_call_interfaces` dynamic ACL enforcement.
    ControlInterfacesV1,
    /// Versioned Signal Bus schema reflection (`SignalSpec.contract: SignalContract`).
    SignalContractsV1,
    /// Host-managed declarative `[config]` hot-reload pushes (`ExtensionServerFrame::ConfigChanged`).
    ConfigHotReload,
    /// Stateless Ed25519-signed `blob.presign` `?ticket=` download URLs.
    BlobTickets,
    /// Cooperative non-destructive detach (`ExtensionServerFrame::CapabilityDetach`) for
    /// `InterruptPolicy::Detach` capabilities so extensions hand off background work and return
    /// their normal `CapabilityResult` handle on `Priority::High` / `Priority::Urgent` arrivals.
    CapabilityDetach,
    /// Per-extension `StaticSlot` aggregate byte quota raised from the legacy `8 KiB` (`8_192 B`)
    /// limit to `16 KiB` (`16_384 B`). Hosts that do not advertise this feature (`oms <= v0.1.6`)
    /// enforce [`crate::runtime::LEGACY_MAX_SLOT_BYTES_PER_EXTENSION`].
    SlotQuota16k,
}

impl ExtensionFeature {
    /// Complete set of optional features supported by this O-Machine host/kernel generation.
    pub const ALL_SUPPORTED: &'static [Self] = &[
        Self::ControlInterfacesV1,
        Self::SignalContractsV1,
        Self::ConfigHotReload,
        Self::BlobTickets,
        Self::CapabilityDetach,
        Self::SlotQuota16k,
    ];

    /// Canonical lowercase `snake_case` wire label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ControlInterfacesV1 => "control_interfaces_v1",
            Self::SignalContractsV1 => "signal_contracts_v1",
            Self::ConfigHotReload => "config_hot_reload",
            Self::BlobTickets => "blob_tickets",
            Self::CapabilityDetach => "capability_detach",
            Self::SlotQuota16k => "slot_quota_16k",
        }
    }

    /// Parses a known [`ExtensionFeature`] wire label, returning `None` for unknown future features.
    #[must_use]
    pub fn from_wire_name(raw: &str) -> Option<Self> {
        match raw {
            "control_interfaces_v1" => Some(Self::ControlInterfacesV1),
            "signal_contracts_v1" => Some(Self::SignalContractsV1),
            "config_hot_reload" => Some(Self::ConfigHotReload),
            "blob_tickets" => Some(Self::BlobTickets),
            "capability_detach" => Some(Self::CapabilityDetach),
            "slot_quota_16k" => Some(Self::SlotQuota16k),
            _ => None,
        }
    }

    /// Validates wire syntax for any feature identifier (`1..=64` ASCII `[a-z0-9_]`, starts `[a-z]`).
    #[must_use]
    pub fn is_valid_wire_name(raw: &str) -> bool {
        let bytes = raw.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    }

    /// Returns the canonical sorted set of supported host feature wire names.
    #[must_use]
    pub fn supported_wire_names() -> std::collections::BTreeSet<String> {
        Self::ALL_SUPPORTED
            .iter()
            .map(|f| f.as_str().to_owned())
            .collect()
    }
}

impl fmt::Display for ExtensionFeature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
