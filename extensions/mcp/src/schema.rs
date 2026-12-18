// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic MCP tool-name sanitization (`<= 32` chars), lossless self-contained JSON Schema
//! normalization (internal RFC 6901 `$ref` inlining, meta-keyword stripping, universal `const` →
//! `enum`), and canonical SHA-256 manifest hashing for anti-rug-pull detection.
//!
//! Provider-specific wire adaptations (such as Google Gemini `parametersJsonSchema` tweaks) live
//! strictly in `crates/oracle/src/protocol/` so kernel pre-validation and all providers observe
//! complete, untruncated tool schemas.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::hash::BuildHasher;

use proto::capability::{CapabilityEffect, MAX_CAPABILITY_NAME_LEN};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::contract::McpServerSpec;

const MAX_SCHEMA_DEPTH: usize = 32;

/// Pure document-level / reference-container meta-keywords stripped once internal `$ref` pointers
/// have been inlined. Validation keywords (`anyOf`, `oneOf`, `allOf`, `additionalProperties`,
/// `prefixItems`, multi-type `type: [...]`, non-string `enum`, etc.) are never stripped.
const STRIPPED_META_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "$defs",
    "definitions",
    "$comment",
    "$vocabulary",
    "$anchor",
    "$dynamicAnchor",
];

/// Non-validating JSON Schema annotation keywords safe to overlay onto a resolved `$ref` or
/// single-element `allOf` wrapper without altering validation semantics.
const ANNOTATION_KEYWORDS: &[&str] = &[
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
];

/// Canonical descriptor of one normalized MCP tool used to compute a stable manifest hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolManifestEntry {
    /// Original upstream MCP tool name.
    pub raw_name: String,
    /// Sanitized O-Machine capability name (`<= 32` chars).
    pub capability_name: String,
    /// Effective tool description surfaced to the model.
    pub description: String,
    /// Normalized cross-provider JSON Schema.
    pub params_schema: Value,
    /// Upstream MCP `annotations.readOnlyHint` value (pinned against silent rug-pull flips).
    pub read_only_hint: Option<bool>,
}

/// Resolves the effective [`CapabilityEffect`] for one upstream MCP tool using deterministic
/// fail-closed precedence:
///
/// 1. Explicit per-tool override in [`McpServerSpec::tool_effects`] (wins over upstream hints).
/// 2. Upstream MCP `annotations.readOnlyHint == Some(true)` → [`CapabilityEffect::ReadOnly`].
/// 3. Fail-closed default → [`CapabilityEffect::Immediate`].
#[must_use]
pub fn resolve_mcp_tool_effect(
    spec: &McpServerSpec,
    raw_name: &str,
    read_only_hint: Option<bool>,
) -> CapabilityEffect {
    if let Some(overridden) = spec.tool_effects.get(raw_name) {
        return overridden.clone();
    }
    if read_only_hint == Some(true) {
        return CapabilityEffect::read_only(Vec::new());
    }
    CapabilityEffect::default()
}

/// Canonical descriptor of one SEP-2640 skill used to compute a stable anti-rug-pull manifest hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillManifestEntry {
    /// Original upstream MCP skill name.
    pub raw_name: String,
    /// Mounted O-Machine skill identifier.
    pub mounted_name: String,
    /// Declared Tier-1 skill description.
    pub description: String,
    /// Sorted `(relative_path, sha256_digest, size_bytes)` entries covering every file in the skill.
    pub files: Vec<(String, String, u64)>,
}

/// Deterministically sanitizes an upstream MCP tool name into a valid `1..=32`-char ASCII
/// `[a-zA-Z0-9_-]` `CapabilitySpec::name`, resolving length overflow or collisions within `used`
/// via a compact FNV-1a hex suffix.
pub fn sanitize_mcp_tool_name<S: BuildHasher>(
    raw_name: &str,
    used: &mut HashSet<String, S>,
) -> String {
    let mut cleaned = String::with_capacity(raw_name.len());
    let mut prev_underscore = false;
    for ch in raw_name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            cleaned.push(ch);
            prev_underscore = false;
        } else if ch == '_' {
            if !prev_underscore {
                cleaned.push('_');
                prev_underscore = true;
            }
        } else if !prev_underscore && !cleaned.is_empty() {
            cleaned.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = cleaned.trim_matches('_');
    let base = if trimmed.is_empty() { "tool" } else { trimmed };

    if base.len() <= MAX_CAPABILITY_NAME_LEN && used.insert(base.to_owned()) {
        return base.to_owned();
    }

    let max_prefix = MAX_CAPABILITY_NAME_LEN.saturating_sub(5);
    let prefix = base[..max_prefix.min(base.len())].trim_end_matches('_');
    let prefix = if prefix.is_empty() { "tool" } else { prefix };

    for salt in 0_u32.. {
        let salt_str = salt.to_string();
        let hash = if salt == 0 {
            fnv1a_32(&[raw_name])
        } else {
            fnv1a_32(&[raw_name, &salt_str])
        };
        let tag = ((hash >> 16) ^ (hash & 0xffff)) & 0xffff;
        let candidate = format!("{prefix}_{tag:04x}");
        if candidate.len() <= MAX_CAPABILITY_NAME_LEN && used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("unbounded salt loop always produces a unique tool name")
}

/// Normalizes an MCP Draft 7 / Draft 2020-12 `inputSchema` object into a lossless, self-contained
/// root `{"type": "object", "properties": ...}` JSON Schema without truncating unions, multi-type
/// arrays, dynamic maps, tuples, or unconstrained JSON values.
#[must_use]
pub fn normalize_mcp_input_schema(root: &Map<String, Value>) -> Value {
    let root_val = Value::Object(root.clone());
    let mut active_refs = HashSet::new();
    let normalized = normalize_schema_object(&root_val, &root_val, &mut active_refs, 0);

    let mut obj = match normalized {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    obj.insert("type".to_owned(), Value::String("object".to_owned()));
    if !obj.get("properties").is_some_and(Value::is_object) {
        obj.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    // Only prune mathematically unsatisfiable `required` keys (absent from `properties` on an
    // explicitly closed simple object with `additionalProperties: false` and no combinators).
    let is_closed_simple_object = obj.get("additionalProperties") == Some(&Value::Bool(false))
        && !obj.contains_key("anyOf")
        && !obj.contains_key("oneOf")
        && !obj.contains_key("allOf")
        && !obj.contains_key("patternProperties");
    if is_closed_simple_object && let Some(Value::Array(req)) = obj.get("required") {
        let prop_keys: HashSet<String> = obj
            .get("properties")
            .and_then(Value::as_object)
            .map_or_default(|p| p.keys().cloned().collect());
        let filtered: Vec<Value> = req
            .iter()
            .filter_map(Value::as_str)
            .filter(|k| prop_keys.contains(*k))
            .map(|k| Value::String(k.to_owned()))
            .collect();
        if filtered.is_empty() {
            obj.remove("required");
        } else {
            obj.insert("required".to_owned(), Value::Array(filtered));
        }
    }
    Value::Object(obj)
}

/// Computes a deterministic SHA-256 hex digest across all normalized tools and SEP-2640 skills
/// advertised by an MCP server for anti-rug-pull pinning.
///
/// When `skills` is empty, the digest is byte-for-byte identical to the original tool-only
/// manifest digest so servers without SEP-2640 skills experience zero spurious drift warnings.
#[must_use]
pub fn compute_manifest_sha256(
    entries: &[ToolManifestEntry],
    skills: &[SkillManifestEntry],
) -> String {
    let mut sorted_tools: Vec<&ToolManifestEntry> = entries.iter().collect();
    sorted_tools.sort_by(|a, b| a.raw_name.cmp(&b.raw_name));

    let mut hasher = Sha256::new();
    hasher.update(b"o-machine-mcp-manifest-v1\n");
    for entry in sorted_tools {
        hasher.update(entry.raw_name.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.capability_name.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(entry.description.as_bytes());
        hasher.update(b"\x1f");
        let canonical = canonicalize_json(&entry.params_schema);
        if let Ok(encoded) = serde_json::to_vec(&canonical) {
            hasher.update(&encoded);
        }
        hasher.update(b"\x1f");
        match entry.read_only_hint {
            Some(true) => hasher.update(b"ro=true"),
            Some(false) => hasher.update(b"ro=false"),
            None => hasher.update(b"ro=none"),
        }
        hasher.update(b"\n");
    }
    if !skills.is_empty() {
        hasher.update(b"\x1eo-machine-mcp-skills-v1\n");
        hash_skill_manifest_entries(&mut hasher, skills);
    }
    encode_hex(&hasher.finalize())
}

/// Computes a deterministic SHA-256 hex digest covering only a server's active SEP-2640 skills
/// so unchanged catalog refreshes skip redundant `resources/read` and `SkillsSync` churn.
#[must_use]
pub fn compute_skills_snapshot_sha256(skills: &[SkillManifestEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"o-machine-mcp-skills-snapshot-v1\n");
    hash_skill_manifest_entries(&mut hasher, skills);
    encode_hex(&hasher.finalize())
}

fn hash_skill_manifest_entries(hasher: &mut Sha256, skills: &[SkillManifestEntry]) {
    let mut sorted: Vec<&SkillManifestEntry> = skills.iter().collect();
    sorted.sort_by(|a, b| {
        a.mounted_name
            .cmp(&b.mounted_name)
            .then_with(|| a.raw_name.cmp(&b.raw_name))
    });
    for skill in sorted {
        hasher.update(skill.raw_name.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(skill.mounted_name.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(skill.description.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(
            u64::try_from(skill.files.len())
                .unwrap_or(u64::MAX)
                .to_be_bytes(),
        );
        for (path, digest, size_bytes) in &skill.files {
            hasher.update(b"\x1d");
            hasher.update(path.as_bytes());
            hasher.update(b"\x1f");
            hasher.update(digest.as_bytes());
            hasher.update(b"\x1f");
            hasher.update(size_bytes.to_be_bytes());
        }
        hasher.update(b"\n");
    }
}

/// Computes a deterministic SHA-256 hex digest covering everything registered in a
/// `CapabilityGroup` (`exposure`, `claim`, `instructions`, local `tool_effects`, and normalized
/// tool manifest) so unchanged `tools/list_changed` refreshes skip `CapabilityRegistry::register_group`
/// while local operator `tool_effects` edits trigger immediate re-registration without false pin drift.
#[must_use]
pub fn compute_group_snapshot_sha256(
    exposure_tag: &str,
    claim: Option<&str>,
    instructions: Option<&str>,
    tool_effects: &BTreeMap<String, CapabilityEffect>,
    manifest_sha256: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"o-machine-mcp-group-v2\n");
    hasher.update(exposure_tag.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(claim.unwrap_or("").as_bytes());
    hasher.update(b"\x1f");
    hasher.update(instructions.unwrap_or("").as_bytes());
    hasher.update(b"\x1f");
    for (raw_name, effect) in tool_effects {
        hasher.update(b"\x1d");
        hasher.update(raw_name.as_bytes());
        hasher.update(b"=");
        if let Ok(val) = serde_json::to_value(effect) {
            let canonical = canonicalize_json(&val);
            if let Ok(encoded) = serde_json::to_vec(&canonical) {
                hasher.update(&encoded);
            }
        }
    }
    hasher.update(b"\x1f");
    hasher.update(manifest_sha256.as_bytes());
    encode_hex(&hasher.finalize())
}

fn resolve_json_pointer<'a>(root: &'a Value, ref_ptr: &str) -> Option<&'a Value> {
    if ref_ptr == "#" {
        return Some(root);
    }
    let fragment = ref_ptr.strip_prefix("#/")?;
    let decoded = percent_decode_fragment(fragment);
    let pointer = format!("/{decoded}");
    root.pointer(&pointer)
}

fn percent_decode_fragment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Normalizes a JSON Schema node into a JSON Schema object (`Value::Object`) so every property,
/// combinator branch, and sub-schema slot is accepted by all providers without fabricating types.
fn normalize_schema_object(
    node: &Value,
    root: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return Value::Object(Map::new());
    }
    match node {
        Value::Object(map) => normalize_object(map, root, active_refs, depth),
        Value::Bool(false) => json!({ "not": {} }),
        _ => Value::Object(Map::new()),
    }
}

fn normalize_subschema_or_bool(
    node: &Value,
    root: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    match node {
        Value::Bool(b) => Value::Bool(*b),
        other => normalize_schema_object(other, root, active_refs, depth),
    }
}

fn normalize_object(
    map: &Map<String, Value>,
    root: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if let Some(Value::String(ref_ptr)) = map.get("$ref") {
        return resolve_ref_node(ref_ptr, map, root, active_refs, depth);
    }

    let has_tuple_items = matches!(map.get("items"), Some(Value::Array(_)));
    let mut out = Map::with_capacity(map.len());
    for (key, val) in map {
        if STRIPPED_META_KEYWORDS.contains(&key.as_str())
            || key == "const"
            || (has_tuple_items && key == "additionalItems")
        {
            continue;
        }
        normalize_keyword(&mut out, key, val, root, active_refs, depth);
    }

    // Draft-07 tuple `items: [...]` + optional `additionalItems` upgrades losslessly to
    // Draft 2020-12 `prefixItems: [...]` + `items`.
    if has_tuple_items && let Some(addl_items) = map.get("additionalItems") {
        out.insert(
            "items".to_owned(),
            normalize_subschema_or_bool(addl_items, root, active_refs, depth + 1),
        );
    }

    // Draft-04 boolean `exclusiveMinimum` / `exclusiveMaximum` upgrades losslessly to Draft 2020-12
    // numeric bounds so `jsonschema` Draft 2020-12 compilation never rejects legacy schemas.
    upgrade_draft04_exclusive_bound(&mut out, "exclusiveMinimum", "minimum");
    upgrade_draft04_exclusive_bound(&mut out, "exclusiveMaximum", "maximum");

    if let Some(const_val) = map.get("const") {
        apply_lossless_const(&mut out, const_val);
    }

    // Unwrap pure single-element `allOf` annotation wrappers (common in Pydantic/Zod around
    // `$ref`) while preserving multi-branch `allOf` and any sibling validation constraints intact.
    if let Some(Value::Array(branches)) = out.get("allOf")
        && branches.len() == 1
        && branches[0].is_object()
        && out
            .keys()
            .all(|k| k == "allOf" || ANNOTATION_KEYWORDS.contains(&k.as_str()))
        && let Some(Value::Array(mut arr)) = out.remove("allOf")
        && let Some(Value::Object(mut unwrapped)) = arr.pop()
    {
        for (k, v) in out {
            unwrapped.insert(k, v);
        }
        return Value::Object(unwrapped);
    }

    Value::Object(out)
}

fn normalize_keyword(
    out: &mut Map<String, Value>,
    key: &str,
    val: &Value,
    root: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) {
    match key {
        "properties" | "patternProperties" | "dependentSchemas" => {
            if let Value::Object(entries) = val {
                let mut clean = Map::with_capacity(entries.len());
                for (entry_name, entry_schema) in entries {
                    clean.insert(
                        entry_name.clone(),
                        normalize_schema_object(entry_schema, root, active_refs, depth + 1),
                    );
                }
                out.insert(key.to_owned(), Value::Object(clean));
            }
        }
        "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
            if let Value::Array(branches) = val {
                let normalized: Vec<Value> = branches
                    .iter()
                    .map(|branch| normalize_schema_object(branch, root, active_refs, depth + 1))
                    .collect();
                out.insert(key.to_owned(), Value::Array(normalized));
            }
        }
        "items" => match val {
            Value::Object(_) => {
                out.insert(
                    "items".to_owned(),
                    normalize_schema_object(val, root, active_refs, depth + 1),
                );
            }
            Value::Array(tuple_items) => {
                let normalized: Vec<Value> = tuple_items
                    .iter()
                    .map(|item| normalize_schema_object(item, root, active_refs, depth + 1))
                    .collect();
                out.insert("prefixItems".to_owned(), Value::Array(normalized));
            }
            Value::Bool(b) => {
                out.insert("items".to_owned(), Value::Bool(*b));
            }
            _ => {}
        },
        "additionalProperties" | "unevaluatedProperties" | "unevaluatedItems" => {
            out.insert(
                key.to_owned(),
                normalize_subschema_or_bool(val, root, active_refs, depth + 1),
            );
        }
        "contains" | "propertyNames" | "not" | "if" | "then" | "else" => {
            out.insert(
                key.to_owned(),
                normalize_schema_object(val, root, active_refs, depth + 1),
            );
        }
        "required" => {
            if let Value::Array(req) = val {
                let mut seen = HashSet::with_capacity(req.len());
                let clean: Vec<Value> = req
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| seen.insert(*s))
                    .map(|s| Value::String(s.to_owned()))
                    .collect();
                if !clean.is_empty() {
                    out.insert("required".to_owned(), Value::Array(clean));
                }
            }
        }
        _ => {
            out.insert(key.to_owned(), val.clone());
        }
    }
}

fn resolve_ref_node(
    ref_ptr: &str,
    siblings: &Map<String, Value>,
    root: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    let target = if let Some(target_val) = resolve_json_pointer(root, ref_ptr)
        && active_refs.insert(ref_ptr.to_owned())
    {
        let resolved = normalize_schema_object(target_val, root, active_refs, depth + 1);
        active_refs.remove(ref_ptr);
        resolved
    } else {
        Value::Object(Map::new())
    };

    let mut annotations = Map::new();
    let mut validation_siblings = Map::new();
    for (k, v) in siblings {
        if k == "$ref" || STRIPPED_META_KEYWORDS.contains(&k.as_str()) {
            continue;
        }
        if ANNOTATION_KEYWORDS.contains(&k.as_str()) {
            annotations.insert(k.clone(), v.clone());
        } else {
            validation_siblings.insert(k.clone(), v.clone());
        }
    }

    if validation_siblings.is_empty() {
        let mut out = match target {
            Value::Object(obj) => obj,
            _ => Map::new(),
        };
        for (k, v) in annotations {
            out.insert(k, v);
        }
        return Value::Object(out);
    }

    let sibling_norm = normalize_object(&validation_siblings, root, active_refs, depth + 1);
    let target_is_empty = target.as_object().is_some_and(Map::is_empty);
    if target_is_empty {
        let mut out = match sibling_norm {
            Value::Object(obj) => obj,
            _ => Map::new(),
        };
        for (k, v) in annotations {
            out.insert(k, v);
        }
        return Value::Object(out);
    }

    let mut out = annotations;
    out.insert("allOf".to_owned(), Value::Array(vec![target, sibling_norm]));
    Value::Object(out)
}

fn upgrade_draft04_exclusive_bound(
    out: &mut Map<String, Value>,
    exclusive_key: &str,
    inclusive_key: &str,
) {
    match out.get(exclusive_key) {
        Some(Value::Bool(true)) => {
            if let Some(bound) = out.remove(inclusive_key) {
                out.insert(exclusive_key.to_owned(), bound);
            } else {
                out.remove(exclusive_key);
            }
        }
        Some(Value::Bool(false)) => {
            out.remove(exclusive_key);
        }
        _ => {}
    }
}

/// Losslessly normalizes `"const": v` into `"enum": [v]` (preserving any existing `"type"`, or
/// inferring it from `v` across all JSON types) so providers like `DeepSeek` and Gemini accept
/// constant discriminators without losing validation semantics.
fn apply_lossless_const(out: &mut Map<String, Value>, const_val: &Value) {
    if out.contains_key("enum") {
        out.insert("const".to_owned(), const_val.clone());
        return;
    }
    out.insert("enum".to_owned(), Value::Array(vec![const_val.clone()]));
    out.entry("type".to_owned())
        .or_insert_with(|| Value::String(infer_json_type(const_val).to_owned()));
}

fn infer_json_type(val: &Value) -> &'static str {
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

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut sorted = Map::with_capacity(entries.len());
            for (k, v) in entries {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

fn fnv1a_32(parts: &[&str]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
