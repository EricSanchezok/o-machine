// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure semantic-free hierarchical memory bank path and ACL glob pattern validation.
//!
//! Banks are opaque `/`-separated paths (e.g. `self/private`, `self/prefs`, `work/o-machine`,
//! `bot/b_01`, `share/family`, `peer/m_alice`). Patterns match either `"*"` (all banks), an exact
//! bank path, or `<prefix>/*` (recursive descendants strictly under `<prefix>/`).

use proto::BotId;

use crate::contract::{BANK_BOT_PREFIX, BANK_SELF_PREFIX, MAX_BANK_PATH_LEN, MemoryError, Result};

/// Validates a concrete hierarchical bank path (`1..=128` ASCII bytes, `/`-separated lowercase
/// `[a-z0-9_.-]` segments, no empty segments, no `.` / `..`, no `*`).
pub fn validate_bank_path(bank: &str) -> Result<()> {
    if bank.is_empty() || bank.len() > MAX_BANK_PATH_LEN {
        return Err(MemoryError::InvalidArgument(format!(
            "bank path '{bank}' must be 1..={MAX_BANK_PATH_LEN} bytes"
        )));
    }
    if bank.starts_with('/') || bank.ends_with('/') {
        return Err(MemoryError::InvalidArgument(format!(
            "bank path '{bank}' must not start or end with '/'"
        )));
    }
    for segment in bank.split('/') {
        validate_bank_segment(bank, segment)?;
    }
    Ok(())
}

/// Validates a bank ACL pattern (`"*"`, an exact bank path, or `<valid_bank_path>/*`).
pub fn validate_bank_pattern(pattern: &str) -> Result<()> {
    if pattern == "*" {
        return Ok(());
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        validate_bank_path(prefix)?;
        return Ok(());
    }
    validate_bank_path(pattern)
}

/// Returns `true` when `bank` matches `pattern`.
///
/// - `"*"` matches every valid bank path.
/// - `"<prefix>/*"` matches any bank strictly beneath `"<prefix>/"` (e.g. `"work/*"` matches
///   `"work/o-machine"` and `"work/o-machine/sub"`, but not `"work"` or `"worker/a"`).
/// - Exact patterns match `pattern == bank`.
#[must_use]
pub fn bank_pattern_matches(pattern: &str, bank: &str) -> bool {
    if pattern == "*" {
        return !bank.is_empty();
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        return bank
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1);
    }
    pattern == bank
}

/// Returns `true` when two validated bank patterns can match at least one common concrete bank.
#[must_use]
pub fn bank_patterns_overlap(a: &str, b: &str) -> bool {
    if a == "*" || b == "*" {
        return !a.is_empty() && !b.is_empty();
    }
    match (a.strip_suffix("/*"), b.strip_suffix("/*")) {
        (Some(pa), Some(pb)) => {
            pa == pb || bank_pattern_matches(a, pb) || bank_pattern_matches(b, pa)
        }
        (Some(_), None) => bank_pattern_matches(a, b),
        (None, Some(_)) => bank_pattern_matches(b, a),
        (None, None) => a == b,
    }
}

/// Returns the canonical private bank path for `bot_id` (`"bot/<bot_id>"`).
#[must_use]
pub fn bot_private_bank(bot_id: &BotId) -> String {
    format!("{BANK_BOT_PREFIX}{bot_id}")
}

/// Returns `true` when `bank` belongs to the personal `self/*` namespace.
#[must_use]
pub fn is_self_bank(bank: &str) -> bool {
    bank.starts_with(BANK_SELF_PREFIX)
}

/// Returns `true` when `bank` belongs to a per-bot `bot/*` namespace.
#[must_use]
pub fn is_bot_bank(bank: &str) -> bool {
    bank.starts_with(BANK_BOT_PREFIX)
}

/// Returns `true` when `bank` is a shared/non-private bank (neither `self/*` nor `bot/*`),
/// such as `work/*`, `share/*`, or `peer/*`.
#[must_use]
pub fn is_shared_bank(bank: &str) -> bool {
    !is_self_bank(bank) && !is_bot_bank(bank)
}

fn validate_bank_segment(full: &str, segment: &str) -> Result<()> {
    if segment.is_empty() {
        return Err(MemoryError::InvalidArgument(format!(
            "bank path '{full}' must not contain empty '//' segments"
        )));
    }
    if segment == "." || segment == ".." {
        return Err(MemoryError::InvalidArgument(format!(
            "bank path '{full}' must not contain '.' or '..' traversal segments"
        )));
    }
    let valid_chars = segment
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'));
    if !valid_chars {
        return Err(MemoryError::InvalidArgument(format!(
            "bank path '{full}' contains invalid characters in segment '{segment}' (allowed: lowercase ASCII [a-z0-9_.-])"
        )));
    }
    Ok(())
}
