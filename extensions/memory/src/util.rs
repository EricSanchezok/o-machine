// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared internal time, UTC calendar formatting, UTF-8 byte truncation, and private `0700`/`0600`
//! filesystem helpers used across storage, retrieval, ONNX model cache, and Warm Observer modules.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use crate::contract::{MemoryError, Result};

use proto::time::UtcDateTime;
pub(crate) use proto::time::{
    MS_PER_DAY, days_from_civil, format_utc_date, is_valid_civil_date, parse_utc_date_or_rfc3339_ms,
};

/// Returns the current wall-clock Unix epoch timestamp in milliseconds.
#[inline]
#[must_use]
pub(crate) fn current_unix_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

/// Formats a Unix epoch ms timestamp as `YYYY-MM-DD Day HH:MM` (UTC), e.g. `2026-12-07 Mon 14:20`.
#[must_use]
pub(crate) fn format_utc_datetime(epoch_ms: i64) -> String {
    let dt = UtcDateTime::from_unix_ms(epoch_ms);
    format!(
        "{:04}-{:02}-{:02} {} {:02}:{:02}",
        dt.year, dt.month, dt.day, dt.weekday, dt.hour, dt.minute
    )
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `"..."` when truncated.
#[must_use]
pub(crate) fn truncate_chars_ellipsis(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

/// Computes canonical lowercase 64-character hex SHA-256 digest of `bytes`.
#[must_use]
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Extracts the first balanced outermost `{ ... }` JSON object slice from `raw`, tolerating
/// optional markdown code fences and escaped quotes inside JSON strings.
#[must_use]
pub(crate) fn extract_outermost_json_object(raw: &str) -> Option<&str> {
    let trimmed = strip_markdown_fence(raw.trim());
    let start = trimmed.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (offset, ch) in trimmed[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end = start + offset + ch.len_utf8();
                    return Some(&trimmed[start..end]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extracts the outermost `{ ... }` JSON object, normalizes duplicate keys via
/// `serde_json::Value` (RFC 8259 last-write-wins), and deserializes into `T`.
pub(crate) fn parse_llm_json_object<T: DeserializeOwned>(raw: &str, context: &str) -> Result<T> {
    let slice = extract_outermost_json_object(raw).ok_or_else(|| {
        MemoryError::InvalidArgument(format!("{context} did not contain a valid JSON object"))
    })?;
    let value: serde_json::Value = serde_json::from_str(slice)
        .map_err(|err| MemoryError::InvalidArgument(format!("parse {context} JSON: {err}")))?;
    serde_json::from_value(value)
        .map_err(|err| MemoryError::InvalidArgument(format!("decode {context} JSON: {err}")))
}

/// Strips a single outer markdown code fence (` ```... `) when present.
#[must_use]
pub(crate) fn strip_markdown_fence(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("```")
        && let Some(newline_pos) = rest.find('\n')
    {
        let body = &rest[newline_pos + 1..];
        if let Some(closing) = body.rfind("```") {
            return body[..closing].trim();
        }
        return body.trim();
    }
    s
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes strictly on character boundaries.
#[must_use]
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Creates `dir` and all missing ancestors, tightening permissions to `0700` on Unix.
pub(crate) fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Tightens an existing file's permissions to `0600` on Unix (no-op elsewhere).
pub(crate) fn enforce_file_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if path.exists() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}
