// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, zero-`std::env` parser, validator, and comment-preserving atomic `0600` writer for
//! `<data-dir>/secrets.env` provider credentials.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use host::fs::{verify_secret_file_permissions, write_secret_0600_atomic};
use zeroize::Zeroize as _;

use crate::env::OMACHINE_RECOVERY_KEY;
use crate::error::{Result, ServerError};

const SECRETS_ENV_HEADER: &str = "\
# O-Machine Server static provider & secret credentials (0600).\n\
# Entries here are specific to this O-Machine instance and take precedence over ambient environment variables.\n";

/// Derives the canonical environment variable name for a custom `[oracle.providers.<id>]` API key
/// (e.g. `"my-ollama"` -> `"OMACHINE_PROVIDER_MY_OLLAMA_API_KEY"`).
#[must_use]
pub fn custom_provider_env_var(provider_id: &str) -> String {
    let mut slug = String::new();
    let mut prev_underscore = false;
    for ch in provider_id.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "OMACHINE_PROVIDER_CUSTOM_API_KEY".to_owned()
    } else {
        format!("OMACHINE_PROVIDER_{trimmed}_API_KEY")
    }
}

/// Atomically creates or updates `<data-dir>/secrets.env` with strict `0600` permissions while
/// preserving existing comments and unrelated entries.
///
/// Returns `Ok(false)` without touching disk when `updates` is empty. Refuses to persist the
/// offline cold [`OMACHINE_RECOVERY_KEY`], invalid env keys, or multiline values.
pub fn upsert_secrets_env_atomic(path: &Path, updates: &BTreeMap<String, String>) -> Result<bool> {
    if updates.is_empty() {
        return Ok(false);
    }
    for (key, val) in updates {
        validate_secret_env_entry(key, val)?;
    }

    let mut existing_raw = if path.exists() {
        verify_secret_file_permissions(path)?;
        Some(fs::read_to_string(path).map_err(|err| {
            ServerError::Config(format!("failed to read '{}': {err}", path.display()))
        })?)
    } else {
        None
    };

    let mut rendered = merge_secrets_env_lines(existing_raw.as_deref(), updates);
    if let Some(mut raw) = existing_raw.take() {
        raw.zeroize();
    }
    let write_res = write_secret_0600_atomic(path, rendered.as_bytes());
    rendered.zeroize();
    write_res?;
    Ok(true)
}

/// Returns `true` when `key` is a valid POSIX shell identifier (`^[A-Za-z_][A-Za-z0-9_]*$`).
#[must_use]
pub fn is_valid_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn parse_secrets_env_str(
    raw: &str,
    source_label: &str,
) -> Result<BTreeMap<String, String>> {
    let mut vars = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = strip_export_prefix(trimmed);
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: expected KEY=VALUE assignment"
            )));
        };
        let key = raw_key.trim();
        if !is_valid_env_key(key) {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: invalid environment variable name '{key}'"
            )));
        }
        let value = parse_env_value(raw_val.trim(), source_label, line_no)?;
        vars.insert(key.to_owned(), value);
    }
    Ok(vars)
}

fn merge_secrets_env_lines(
    existing_raw: Option<&str>,
    updates: &BTreeMap<String, String>,
) -> String {
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();

    if let Some(raw) = existing_raw {
        for line in raw.lines() {
            if let Some(key) = extract_line_env_key(line)
                && updates.contains_key(key)
            {
                if let Some(new_val) = remaining.remove(key) {
                    out_lines.push(format!("{key}={}", format_env_value(&new_val)));
                }
                // Drop subsequent duplicate occurrences of an updated key so bottom-wins
                // parsing never reverts the newly written value.
                continue;
            }
            out_lines.push(line.to_owned());
        }
    } else {
        out_lines.push(SECRETS_ENV_HEADER.trim_end_matches('\n').to_owned());
        out_lines.push(String::new());
    }

    for (key, val) in remaining {
        out_lines.push(format!("{key}={}", format_env_value(&val)));
    }
    let mut body = out_lines.join("\n");
    body.push('\n');
    body
}

fn extract_line_env_key(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let body = strip_export_prefix(trimmed);
    let (raw_key, _) = body.split_once('=')?;
    let key = raw_key.trim();
    is_valid_env_key(key).then_some(key)
}

fn strip_export_prefix(line: &str) -> &str {
    line.strip_prefix("export ")
        .or_else(|| line.strip_prefix("export\t"))
        .map_or(line, str::trim_start)
}

fn parse_env_value(raw: &str, source_label: &str, line_no: usize) -> Result<String> {
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: unterminated double-quoted value"
            )));
        };
        return unescape_double_quoted(inner, source_label, line_no);
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: unterminated single-quoted value"
            )));
        };
        return Ok(inner.to_owned());
    }
    // Strip inline comment only when preceded by whitespace (`KEY=val # note`).
    let mut prev_ws = false;
    for (byte_idx, ch) in raw.char_indices() {
        if ch == '#' && prev_ws {
            return Ok(raw[..byte_idx].trim_end().to_owned());
        }
        prev_ws = ch.is_whitespace();
    }
    Ok(raw.to_owned())
}

fn unescape_double_quoted(inner: &str, source_label: &str, line_no: usize) -> Result<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err(ServerError::Config(format!(
                "{source_label}:{line_no}: trailing backslash in double-quoted value"
            )));
        };
        match escaped {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Ok(out)
}

fn format_env_value(val: &str) -> String {
    let needs_quotes = val.is_empty()
        || val.chars().any(|ch| {
            ch.is_whitespace() || matches!(ch, '#' | '"' | '\'' | '\\' | '$' | '=' | ';' | '`')
        });
    if !needs_quotes {
        return val.to_owned();
    }
    let mut escaped = String::with_capacity(val.len() + 2);
    escaped.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

fn validate_secret_env_entry(key: &str, val: &str) -> Result<()> {
    if !is_valid_env_key(key) {
        return Err(ServerError::Validation(format!(
            "invalid secret environment variable name '{key}'"
        )));
    }
    if key == OMACHINE_RECOVERY_KEY {
        return Err(ServerError::Validation(
            "OMACHINE_RECOVERY_KEY is an offline cold key and must never be persisted to secrets.env"
                .to_owned(),
        ));
    }
    if val.contains('\n') || val.contains('\r') || val.contains('\0') {
        return Err(ServerError::Validation(format!(
            "secret value for '{key}' must be a single line without control characters"
        )));
    }
    Ok(())
}
