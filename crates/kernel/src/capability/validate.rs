// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Precompiled per-capability JSON Schema validation, shared fuzzy-name suggestions, and
//! unified LLM-facing semantic error diagnostics for `kernel::capability`.
//!
//! Architecture rationale and external references live in
//! `docs/decisions/0019-semantic-capability-error-architecture.md`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use jsonschema::Validator;
use jsonschema::error::{TypeKind, ValidationError, ValidationErrorKind};
use proto::Value;
use proto::capability::{
    KERNEL_CAPABILITY_PATCH_BOT, KERNEL_CAPABILITY_SPAWN, KERNEL_CAPABILITY_TALK,
    decode_capability_name, format_capability_error,
};

use crate::error::KernelError;

/// Maximum distinct schema violations included in one error response so massive malformed
/// arrays never flood agent context.
const MAX_VALIDATION_ERRORS: usize = 8;

/// Maximum UTF-8 characters echoed when previewing an offending argument value.
const MAX_VALUE_PREVIEW_CHARS: usize = 80;

/// Maximum visible capability names listed verbatim when no close fuzzy match exists.
const MAX_AVAILABLE_LIST_LEN: usize = 16;

/// Maximum fuzzy candidates surfaced in `"Did you mean: ...?"` suggestions.
const MAX_SUGGESTIONS: usize = 3;

/// Precompiled JSON Schema validator paired with its source schema AST for concise
/// field/variant error diagnostics.
pub(super) struct CompiledSchema {
    validator: Validator,
    schema: Value,
}

impl CompiledSchema {
    /// Compiles `schema` once at capability registration time.
    ///
    /// Returns `None` (logging a warning) if a third-party remote provider supplies an
    /// uncompilable schema so registration stays resilient while first-party specs compile cleanly.
    pub(super) fn compile(capability_name: &str, schema: &Value) -> Option<Self> {
        match jsonschema::options().build(schema) {
            Ok(validator) => Some(Self {
                validator,
                schema: schema.clone(),
            }),
            Err(err) => {
                tracing::warn!(
                    capability = %capability_name,
                    error = %err,
                    "failed to compile capability params_schema; skipping kernel schema pre-validation"
                );
                None
            }
        }
    }

    /// Validates `args` against this precompiled schema, returning up to
    /// [`MAX_VALIDATION_ERRORS`] concise human/model-readable diagnostics.
    pub(super) fn validate(&self, args: &Value) -> std::result::Result<(), Vec<String>> {
        let mut issues = Vec::new();
        let mut seen = BTreeSet::new();
        let mut overflow_count = 0_usize;

        for err in self.validator.iter_errors(args) {
            let line = self.format_validation_error(&err);
            if !seen.insert(line.clone()) {
                continue;
            }
            if issues.len() < MAX_VALIDATION_ERRORS {
                issues.push(line);
            } else {
                overflow_count += 1;
            }
        }

        if issues.is_empty() {
            Ok(())
        } else {
            if overflow_count > 0 {
                issues.push(format!("... and {overflow_count} more validation error(s)"));
            }
            Err(issues)
        }
    }

    fn format_validation_error(&self, err: &ValidationError<'_>) -> String {
        let path = format_instance_path(err.instance_path().as_str());
        let schema_ptr = err.schema_path().as_str();
        let instance = err.instance().as_ref();

        match err.kind() {
            ValidationErrorKind::Required { property } => {
                let field = property.as_str().map_or_else(
                    || preview_json_value(property),
                    std::borrow::ToOwned::to_owned,
                );
                let type_hint = self.lookup_property_type_hint(schema_ptr, &field);
                match type_hint {
                    Some(hint) => format!("{path}: missing required field '{field}' ({hint})"),
                    None => format!("{path}: missing required field '{field}'"),
                }
            }
            ValidationErrorKind::AdditionalProperties { unexpected }
            | ValidationErrorKind::UnevaluatedProperties { unexpected } => {
                self.format_unexpected_properties(&path, schema_ptr, unexpected)
            }
            ValidationErrorKind::Type { kind } => {
                let expected = format_expected_type(kind);
                let actual_type = json_type_name(instance);
                let preview = preview_json_value(instance);
                if instance.is_null() {
                    format!(
                        "{path}: expected {expected}, got null (omit optional fields instead of passing null)"
                    )
                } else {
                    format!("{path}: expected {expected}, got {preview} ({actual_type})")
                }
            }
            ValidationErrorKind::Enum { options } => {
                let preview = preview_json_value(instance);
                let allowed = options.as_array().map_or_else(
                    || preview_json_value(options),
                    |items| {
                        items
                            .iter()
                            .map(preview_json_value)
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                );
                format!("{path}: invalid value {preview}; allowed values: {allowed}")
            }
            ValidationErrorKind::Constant { expected_value } => {
                let preview = preview_json_value(instance);
                let expected = preview_json_value(expected_value);
                format!("{path}: invalid value {preview}; expected {expected}")
            }
            ValidationErrorKind::OneOfNotValid { .. } | ValidationErrorKind::AnyOf { .. } => {
                let preview = preview_json_value(instance);
                match self.summarize_union_variants(schema_ptr) {
                    Some(summary) => {
                        format!(
                            "{path}: {preview} does not match any allowed schema variant (expected one of: {summary})"
                        )
                    }
                    None => format!("{path}: {preview} does not match any allowed schema variant"),
                }
            }
            ValidationErrorKind::OneOfMultipleValid { .. } => {
                format!(
                    "{path}: {} matched multiple mutually-exclusive schema variants",
                    preview_json_value(instance)
                )
            }
            other => format_scalar_or_collection_error(&path, instance, other, err),
        }
    }

    fn lookup_property_type_hint(&self, schema_ptr: &str, field: &str) -> Option<String> {
        let parent_ptr = strip_trailing_pointer_segment(schema_ptr, "required");
        let prop = self
            .schema
            .pointer(parent_ptr)?
            .get("properties")?
            .get(field)?;
        summarize_compact_schema(prop)
    }

    fn format_unexpected_properties(
        &self,
        path: &str,
        schema_ptr: &str,
        unexpected: &[String],
    ) -> String {
        let parent_ptr = schema_ptr
            .strip_suffix("/additionalProperties")
            .or_else(|| schema_ptr.strip_suffix("/unevaluatedProperties"))
            .unwrap_or(schema_ptr);
        let allowed: Vec<&str> = self
            .schema
            .pointer(parent_ptr)
            .and_then(|node| node.get("properties"))
            .and_then(Value::as_object)
            .map_or_default(|props| {
                let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
                keys.sort_unstable();
                keys
            });

        let mut parts = Vec::with_capacity(unexpected.len());
        for bad in unexpected {
            let suggestions = suggest_similar_names(bad, &allowed, 1);
            if let Some(best) = suggestions.first() {
                parts.push(format!("'{bad}' (did you mean '{best}'?)"));
            } else {
                parts.push(format!("'{bad}'"));
            }
        }

        let label = if unexpected.len() == 1 {
            "unknown field"
        } else {
            "unknown fields"
        };
        if allowed.is_empty() {
            format!(
                "{path}: {label} {} (no properties allowed)",
                parts.join(", ")
            )
        } else {
            format!(
                "{path}: {label} {}; allowed fields: {}",
                parts.join(", "),
                allowed.join(", ")
            )
        }
    }

    fn summarize_union_variants(&self, schema_ptr: &str) -> Option<String> {
        let branches = self.schema.pointer(schema_ptr)?.as_array()?;
        let summaries: Vec<String> = branches
            .iter()
            .filter_map(summarize_compact_schema)
            .collect();
        if summaries.is_empty() {
            None
        } else {
            Some(summaries.join(" | "))
        }
    }
}

/// Caller-scoped resolution failure returned by [`super::registry::CapabilityRegistry::resolve_for_caller`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CapabilityRejection {
    /// Requested capability name does not exist in the registry.
    NotFound {
        /// Encoded name requested by the model.
        name: String,
        /// Visibility-safe closest matches from the caller's mounted capabilities.
        suggestions: Vec<String>,
        /// Caller's visible capability names when the total mounted set is small (`<= 16`).
        available_hint: Option<Vec<String>>,
    },
    /// Foreground attempted to invoke a `Bot`-exclusive capability directly.
    NotExposedToForeground {
        /// Encoded capability name.
        name: String,
        /// Owning capability group name suitable for `spawn`/`patch_bot` `groups`.
        group: String,
    },
    /// A specialist `Bot` attempted to invoke a `Foreground`-exclusive capability.
    NotExposedToBot {
        /// Encoded capability name.
        name: String,
    },
    /// A specialist `Bot` attempted to invoke a capability disallowed by its active `BotPolicy`.
    DeniedByBotPolicy {
        /// Encoded capability name.
        name: String,
    },
    /// The capability's enclosing group requires a companion interface not currently mounted on
    /// this caller.
    MissingPrerequisite {
        /// Encoded capability name.
        name: String,
        /// Owning capability group name.
        group: String,
        /// Whether the caller is a `Bot` (`true`) or `Foreground` (`false`).
        is_bot: bool,
    },
    /// A `Bot` attempted a direct JSON tool call for a capability exposed exclusively via `om-call`.
    CliOnlyTool {
        /// Encoded capability name.
        name: String,
        /// Exact `om-call` command fragment (e.g. `"minecraft design_blueprint"`).
        cli_command: String,
        /// Exact mounted workspace `exec` tool name for this Bot (avoiding hardcoded bare `exec`).
        exec_tool: Option<String>,
    },
    /// A script inside `exec` attempted to recursively invoke `workspace@1.0` `exec`/`proc` via `om-call`.
    NestedWorkspaceExec {
        /// Encoded capability name.
        name: String,
    },
    /// A script inside `exec` attempted to call `kernel.talk` via `om-call` (bypasses hop/rate limits).
    CliBridgeTalkDisallowed {
        /// Encoded capability name.
        name: String,
    },
    /// A script inside `exec` attempted to invoke another tool owned by the calling workspace extension.
    CliBridgeSelfReentrant {
        /// Encoded capability name.
        name: String,
    },
}

/// Formats a [`CapabilityRejection`] into a concise, actionable `[<code>] <message>` diagnostic.
pub(super) fn format_resolve_rejection(rejection: &CapabilityRejection) -> String {
    match rejection {
        CapabilityRejection::NotFound {
            name,
            suggestions,
            available_hint,
        } => {
            let mut msg = format!("capability '{name}' not found.");
            if !suggestions.is_empty() {
                let _ = write!(msg, " Did you mean: {}?", suggestions.join(", "));
            } else if let Some(available) = available_hint {
                if available.is_empty() {
                    msg.push_str(" No capabilities are currently mounted for this caller.");
                } else {
                    let _ = write!(msg, " Available capabilities: {}.", available.join(", "));
                }
            } else {
                msg.push_str(
                    " Check the exact '<group>__<tool>' name from your mounted capability declarations.",
                );
            }
            format_capability_error("capability_not_found", &msg)
        }
        CapabilityRejection::NotExposedToForeground { name, group } => format_capability_error(
            "unauthorized",
            &format!(
                "capability '{name}' (group '{group}') is Bot-only and cannot be called directly by Foreground. Delegate to a Bot with group '{group}' via `{KERNEL_CAPABILITY_SPAWN}`, `{KERNEL_CAPABILITY_PATCH_BOT}`, or `{KERNEL_CAPABILITY_TALK}`."
            ),
        ),
        CapabilityRejection::NotExposedToBot { name } => format_capability_error(
            "unauthorized",
            &format!(
                "capability '{name}' is restricted to Foreground; coordinate via `{KERNEL_CAPABILITY_TALK}` (to: \"foreground\") if needed."
            ),
        ),
        CapabilityRejection::DeniedByBotPolicy { name } => format_capability_error(
            "unauthorized",
            &format!(
                "capability '{name}' is not permitted by this bot's policy. Do not retry; inform `foreground` via `{KERNEL_CAPABILITY_TALK}` if you need this capability mounted."
            ),
        ),
        CapabilityRejection::MissingPrerequisite {
            name,
            group,
            is_bot,
        } => {
            let hint = if *is_bot {
                format!(
                    "capability '{name}' (group '{group}') is unavailable because a required companion capability group is not mounted on this bot. Inform `foreground` via `{KERNEL_CAPABILITY_TALK}` if you need it mounted."
                )
            } else {
                format!(
                    "capability '{name}' (group '{group}') is unavailable because a required companion capability group is not mounted."
                )
            };
            format_capability_error("missing_prerequisite", &hint)
        }
        CapabilityRejection::CliOnlyTool {
            name,
            cli_command,
            exec_tool,
        } => {
            let via = exec_tool
                .as_deref()
                .map_or("your workspace shell tool", |tool| tool);
            format_capability_error(
                "cli_only_capability",
                &format!(
                    "'{name}' is not a direct tool call. Run it via `{via}` with `om-call {cli_command} --help`."
                ),
            )
        }
        CapabilityRejection::NestedWorkspaceExec { name } => format_capability_error(
            "nested_workspace_exec",
            &format!(
                "'{name}' cannot be invoked through `om-call`; run shell commands directly inside your script."
            ),
        ),
        CapabilityRejection::CliBridgeTalkDisallowed { name } => format_capability_error(
            "cli_bridge_disallowed",
            &format!(
                "'{name}' cannot be called through `om-call`. Use `om-call notify \"<message>\"` to wake your owning Bot instead."
            ),
        ),
        CapabilityRejection::CliBridgeSelfReentrant { name } => format_capability_error(
            "cli_bridge_self_reentrant",
            &format!(
                "'{name}' belongs to the active workspace node and cannot be invoked reentrantly via `om-call`; operate on workspace files directly or use `--blob-file` / `--save-blobs`."
            ),
        ),
    }
}

/// Formats an upstream malformed/non-object JSON tool-argument parse error.
pub(super) fn format_parse_error(capability_name: &str, parse_err: &str) -> String {
    format_capability_error(
        "invalid_json_arguments",
        &format!(
            "arguments for capability '{capability_name}' could not be parsed as a JSON object: {parse_err}. Pass a single valid JSON object matching the capability schema."
        ),
    )
}

/// Formats one or more kernel JSON Schema validation failures into a single self-correcting reply.
pub(super) fn format_schema_errors(capability_name: &str, issues: &[String]) -> String {
    let mut body = format!("Invalid arguments for '{capability_name}':");
    for issue in issues {
        let _ = write!(body, "\n- {issue}");
    }
    format_capability_error("invalid_arguments", &body)
}

/// Formats a `BeforeCapability` policy denial into an actionable diagnostic.
pub(super) fn format_hook_denied(capability_name: &str, hook_id: &str, reason: &str) -> String {
    format_capability_error(
        "denied",
        &format!(
            "capability '{capability_name}' was denied by hook '{hook_id}': {reason}. Do not repeat the same call unchanged."
        ),
    )
}

/// Formats a `FailClosed` capability hook failure.
pub(super) fn format_hook_failed(capability_name: &str, hook_id: &str, reason: &str) -> String {
    format_capability_error(
        "hook_failed",
        &format!(
            "fail-closed hook '{hook_id}' failed for capability '{capability_name}': {reason}"
        ),
    )
}

/// Formats a sliding idle-timeout failure for `capability_name`.
pub(super) fn format_timeout_error(capability_name: &str, timeout_ms: u64) -> String {
    format_capability_error(
        "capability_timeout",
        &format!(
            "capability '{capability_name}' timed out after {timeout_ms}ms without progress. The operation may have had partial side effects; inspect state before retrying or use a narrower/asynchronous call."
        ),
    )
}

/// Formats a kernel or local capability [`KernelError`] cleanly without leaking internal wire IDs.
pub(super) fn format_kernel_error(capability_name: &str, err: &KernelError) -> String {
    match err {
        KernelError::ExtensionDisconnected { source_id, .. } => format_capability_error(
            err.code(),
            &format!(
                "extension '{source_id}' disconnected while executing '{capability_name}'. Execution outcome is uncertain; verify state or retry once the extension reconnects."
            ),
        ),
        KernelError::CapabilityTimeout { name, timeout_ms } => {
            format_timeout_error(name, *timeout_ms)
        }
        other => format_capability_error(other.code(), &other.to_string()),
    }
}

/// Formats cooperative cancellation feedback for `capability_name`.
pub(super) fn format_cancelled(capability_name: &str) -> String {
    format_capability_error(
        "cancelled",
        &format!("capability '{capability_name}' was cancelled before completion."),
    )
}

/// Formats legacy `InterruptPolicy::Detach` fallback feedback for `capability_name` when a
/// `v0.1.0` remote extension has not negotiated cooperative `ExtensionFeature::CapabilityDetach`.
pub(crate) fn format_detached(capability_name: &str) -> String {
    format_capability_error(
        "detached",
        &format!(
            "capability '{capability_name}' was detached and may still be running externally; check its status before repeating."
        ),
    )
}

/// Formats an unexpected task panic inside a capability handler.
pub(super) fn format_panic(capability_name: &str) -> String {
    format_capability_error(
        "internal_error",
        &format!(
            "capability '{capability_name}' crashed unexpectedly; do not retry the exact same call blindly."
        ),
    )
}

/// Builds visibility-safe [`CapabilityRejection::NotFound`] suggestions from `visible_names`.
pub(super) fn build_not_found_rejection(
    requested_name: &str,
    visible_names: &[&str],
) -> CapabilityRejection {
    let suggestions = suggest_similar_names(requested_name, visible_names, MAX_SUGGESTIONS);
    let available_hint = (suggestions.is_empty() && visible_names.len() <= MAX_AVAILABLE_LIST_LEN)
        .then(|| visible_names.iter().map(|&s| s.to_owned()).collect());
    CapabilityRejection::NotFound {
        name: requested_name.to_owned(),
        suggestions,
        available_hint,
    }
}

/// Ranks up to `limit` closest matches for `query` from `candidates`.
///
/// Prioritizes:
/// 1. Exact case-insensitive match or exact suffix match after `"__"` (catches omitted `<group>__` prefixes).
/// 2. Partial suffix/substring match on the raw capability/field segment.
/// 3. Small optimal-string-alignment (Damerau-Levenshtein) edit distance.
pub(crate) fn suggest_similar_names(query: &str, candidates: &[&str], limit: usize) -> Vec<String> {
    let needle = query.trim();
    if needle.is_empty() || candidates.is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle_lower = needle.to_ascii_lowercase();
    let (_, needle_raw) = decode_capability_name(&needle_lower);
    let max_dist = max_edit_distance(needle_lower.len());
    let raw_max_dist = max_edit_distance(needle_raw.len()).min(4);
    let underscore_suffix = format!("_{needle_lower}");

    let mut scored: Vec<(u8, usize, usize, &str)> = Vec::new();
    for &cand in candidates {
        let cand_lower = cand.to_ascii_lowercase();
        let (_, cand_raw) = decode_capability_name(&cand_lower);
        let full_dist = damerau_levenshtein(&needle_lower, &cand_lower);

        if cand_lower == needle_lower {
            scored.push((0, 0, 0, cand));
            continue;
        }
        if needle_lower.contains("__") && cand_lower.ends_with(&underscore_suffix) {
            scored.push((1, 0, full_dist, cand));
            continue;
        }
        if cand_raw == needle_lower {
            scored.push((1, 1, full_dist, cand));
            continue;
        }
        if cand_raw == needle_raw {
            scored.push((2, 0, full_dist, cand));
            continue;
        }
        if cand_lower.ends_with(&underscore_suffix) {
            scored.push((2, 1, full_dist, cand));
            continue;
        }

        let raw_dist = damerau_levenshtein(needle_raw, cand_raw);
        if full_dist <= max_dist {
            scored.push((3, full_dist, 0, cand));
        } else if raw_dist <= raw_max_dist {
            scored.push((4, raw_dist, full_dist, cand));
        } else if let Some(extra_tokens) = token_overlap_penalty(needle_raw, cand_raw) {
            scored.push((5, extra_tokens, full_dist, cand));
        } else if needle_raw.len() >= 3
            && cand_raw.len() >= 3
            && (cand_raw.contains(needle_raw) || needle_raw.contains(cand_raw))
        {
            let diff = cand_raw.len().abs_diff(needle_raw.len());
            scored.push((6, diff, full_dist, cand));
        }
    }

    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(b.3))
    });
    scored.dedup_by(|a, b| a.3 == b.3);
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, _, name)| name.to_owned())
        .collect()
}

/// Scores identifier similarity by splitting on `_`/`-` tokens (e.g. `yield_time_ms` -> `yield_ms`,
/// `timeout_secs` -> `timeout_ms`, `file_path` -> `path`).
///
/// Matches when every token of the shorter multi-token side appears in the longer side, or when at
/// least two distinct tokens overlap (or one distinctive `>= 4`-char token overlaps across
/// single-token/multi-token names such as `file_path` -> `path`). Returns a smaller penalty for
/// closer token counts.
fn token_overlap_penalty(needle: &str, candidate: &str) -> Option<usize> {
    let mut a: Vec<&str> = needle
        .split(['_', '-'])
        .filter(|tok| !tok.is_empty())
        .collect();
    let mut b: Vec<&str> = candidate
        .split(['_', '-'])
        .filter(|tok| !tok.is_empty())
        .collect();
    if a.is_empty() || b.is_empty() {
        return None;
    }
    a.sort_unstable();
    a.dedup();
    b.sort_unstable();
    b.dedup();

    let shared = a.iter().filter(|tok| b.contains(tok)).count();
    if shared == 0 {
        return None;
    }
    let min_len = a.len().min(b.len());
    let max_len = a.len().max(b.len());
    let subset_match = min_len >= 2 && shared == min_len;
    let multi_token_match = shared >= 2;
    let distinctive_single =
        min_len == 1 && max_len >= 2 && a.iter().any(|tok| tok.len() >= 4 && b.contains(tok));
    if subset_match || multi_token_match || distinctive_single {
        Some((a.len() + b.len()).saturating_sub(shared * 2))
    } else {
        None
    }
}

const fn max_edit_distance(len: usize) -> usize {
    match len {
        0..=1 => 0,
        2..=3 => 1,
        _ => {
            let scaled = len / 3;
            if scaled < 2 {
                2
            } else if scaled > 5 {
                5
            } else {
                scaled
            }
        }
    }
}

fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut prev2 = vec![0_usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0_usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let deletion = prev1[j] + 1;
            let insertion = curr[j - 1] + 1;
            let substitution = prev1[j - 1] + cost;
            let mut best = deletion.min(insertion).min(substitution);
            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                best = best.min(prev2[j - 2] + 1);
            }
            curr[j] = best;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }

    prev1[n]
}

fn format_scalar_or_collection_error(
    path: &str,
    instance: &Value,
    kind: &ValidationErrorKind,
    err: &ValidationError<'_>,
) -> String {
    match kind {
        ValidationErrorKind::Minimum { limit } => {
            format!(
                "{path}: value {} must be >= {limit}",
                preview_json_value(instance)
            )
        }
        ValidationErrorKind::ExclusiveMinimum { limit } => {
            format!(
                "{path}: value {} must be > {limit}",
                preview_json_value(instance)
            )
        }
        ValidationErrorKind::Maximum { limit } => {
            format!(
                "{path}: value {} must be <= {limit}",
                preview_json_value(instance)
            )
        }
        ValidationErrorKind::ExclusiveMaximum { limit } => {
            format!(
                "{path}: value {} must be < {limit}",
                preview_json_value(instance)
            )
        }
        ValidationErrorKind::MinItems { limit } => {
            format!("{path}: array must contain at least {limit} item(s)")
        }
        ValidationErrorKind::MaxItems { limit } => {
            format!("{path}: array must contain at most {limit} item(s)")
        }
        ValidationErrorKind::MinLength { limit } => {
            format!("{path}: string must be at least {limit} character(s)")
        }
        ValidationErrorKind::MaxLength { limit } => {
            format!("{path}: string must be at most {limit} character(s)")
        }
        ValidationErrorKind::Pattern { pattern } => format!(
            "{path}: value {} does not match required pattern '{pattern}'",
            preview_json_value(instance)
        ),
        _ => format!("{path}: {err}"),
    }
}

fn format_instance_path(pointer: &str) -> String {
    if pointer.is_empty() || pointer == "/" {
        return "(root)".to_owned();
    }
    let mut out = String::new();
    for segment in pointer.trim_start_matches('/').split('/') {
        let decoded = segment.replace("~1", "/").replace("~0", "~");
        if decoded.chars().all(|c| c.is_ascii_digit()) && !decoded.is_empty() {
            let _ = write!(out, "[{decoded}]");
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&decoded);
        }
    }
    if out.is_empty() {
        "(root)".to_owned()
    } else {
        out
    }
}

fn strip_trailing_pointer_segment<'a>(pointer: &'a str, segment: &str) -> &'a str {
    let suffix = format!("/{segment}");
    pointer.strip_suffix(&suffix).unwrap_or(pointer)
}

fn format_expected_type(kind: &TypeKind) -> String {
    match kind {
        TypeKind::Single(ty) => ty.to_string(),
        TypeKind::Multiple(set) => set
            .into_iter()
            .map(|ty| ty.to_string())
            .collect::<Vec<_>>()
            .join(" | "),
    }
}

fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn preview_json_value(val: &Value) -> String {
    let raw = serde_json::to_string(val).unwrap_or_else(|_| "<unserializable>".to_owned());
    let mut iter = raw.chars();
    let head: String = iter.by_ref().take(MAX_VALUE_PREVIEW_CHARS).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn single_literal_value(node: &Value) -> Option<&Value> {
    let obj = node.as_object()?;
    if let Some(const_val) = obj.get("const") {
        return Some(const_val);
    }
    if let Some(Value::Array(enums)) = obj.get("enum")
        && enums.len() == 1
    {
        return enums.first();
    }
    None
}

fn summarize_compact_schema(node: &Value) -> Option<String> {
    let obj = node.as_object()?;
    if let Some(lit) = single_literal_value(node) {
        return Some(preview_json_value(lit));
    }
    if let Some(Value::Array(variants)) = obj.get("oneOf").or_else(|| obj.get("anyOf")) {
        let parts: Vec<String> = variants
            .iter()
            .filter_map(summarize_compact_schema)
            .collect();
        if !parts.is_empty() {
            return Some(parts.join(" | "));
        }
    }
    if let Some(Value::Array(branches)) = obj.get("allOf") {
        let parts: Vec<String> = branches
            .iter()
            .filter_map(summarize_compact_schema)
            .collect();
        if !parts.is_empty() {
            return Some(parts.join(" & "));
        }
    }
    let ty = obj.get("type").map(|t| match t {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" | "),
        _ => "value".to_owned(),
    });
    if ty.as_deref() == Some("object") || obj.contains_key("properties") {
        if let Some(Value::Object(props)) = obj.get("properties")
            && !props.is_empty()
        {
            let required: BTreeSet<&str> = obj
                .get("required")
                .and_then(Value::as_array)
                .map_or_default(|arr| arr.iter().filter_map(Value::as_str).collect());
            let mut fields: Vec<String> = Vec::with_capacity(props.len());
            let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
            keys.sort_by_key(|k| (!required.contains(k), *k));
            for key in keys {
                let is_req = required.contains(key);
                if let Some(lit) = props.get(key).and_then(single_literal_value) {
                    fields.push(format!("{key}={}", preview_json_value(lit)));
                } else if is_req {
                    fields.push(key.to_owned());
                } else {
                    fields.push(format!("{key}?"));
                }
            }
            return Some(format!("object{{{}}}", fields.join(", ")));
        }
        return Some("object".to_owned());
    }
    if let Some(Value::Array(enums)) = obj.get("enum") {
        let vals: Vec<String> = enums.iter().map(preview_json_value).collect();
        return Some(format!("enum({})", vals.join(", ")));
    }
    if ty.as_deref() == Some("array") {
        return match obj.get("items").and_then(summarize_compact_schema) {
            Some(item) => Some(format!("array<{item}>")),
            None => Some("array".to_owned()),
        };
    }
    Some(ty.unwrap_or_else(|| "any".to_owned()))
}
