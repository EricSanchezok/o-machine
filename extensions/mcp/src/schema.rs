// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic MCP tool-name sanitization (`<= 32` chars), cross-provider JSON Schema
//! normalization (Gemini / `OpenAI` / Anthropic), and canonical SHA-256 manifest hashing for
//! anti-rug-pull detection.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::hash::BuildHasher;

use proto::capability::{CapabilityEffect, MAX_CAPABILITY_NAME_LEN};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::contract::McpServerSpec;

const MAX_SCHEMA_DEPTH: usize = 12;

/// Keywords stripped from normalized tool parameter schemas so strict provider validators
/// (especially Google Gemini `functionDeclarations.parameters`) accept every MCP tool cleanly.
const STRIPPED_SCHEMA_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "$defs",
    "definitions",
    "$comment",
    "$vocabulary",
    "additionalProperties",
    "default",
    "examples",
    "readOnly",
    "writeOnly",
    "deprecated",
    "title",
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

/// Normalizes an MCP Draft 2020-12 `inputSchema` object into a portable, strict-provider-safe
/// root `{"type": "object", "properties": ...}` JSON Schema.
#[must_use]
pub fn normalize_mcp_input_schema(root: &Map<String, Value>) -> Value {
    let defs = collect_definitions(root);
    let mut active_refs = HashSet::new();
    let normalized = normalize_node(&Value::Object(root.clone()), &defs, &mut active_refs, 0);

    let mut obj = match normalized {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    obj.insert("type".to_owned(), Value::String("object".to_owned()));
    if !obj.get("properties").is_some_and(Value::is_object) {
        obj.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    if let Some(Value::Array(req)) = obj.get("required") {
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

fn collect_definitions(root: &Map<String, Value>) -> BTreeMap<String, Value> {
    let mut defs = BTreeMap::new();
    for section in ["$defs", "definitions"] {
        if let Some(Value::Object(map)) = root.get(section) {
            for (k, v) in map {
                defs.insert(format!("#/{section}/{k}"), v.clone());
            }
        }
    }
    defs
}

fn normalize_node(
    node: &Value,
    defs: &BTreeMap<String, Value>,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if depth >= MAX_SCHEMA_DEPTH {
        return json!({ "type": "object" });
    }
    let Value::Object(map) = node else {
        return json!({ "type": "object" });
    };

    if let Some(Value::String(ref_ptr)) = map.get("$ref") {
        return resolve_ref_node(ref_ptr, map, defs, active_refs, depth);
    }

    if let Some(Value::Array(variants)) = map.get("anyOf").or_else(|| map.get("oneOf"))
        && let Some(collapsed) = collapse_union_variants(variants, map, defs, active_refs, depth)
    {
        return collapsed;
    }

    if let Some(Value::Array(all_of)) = map.get("allOf")
        && let Some(merged) = merge_all_of(all_of, map, defs, active_refs, depth)
    {
        return merged;
    }

    let mut out = Map::new();
    for (key, val) in map {
        if STRIPPED_SCHEMA_KEYWORDS.contains(&key.as_str()) {
            continue;
        }
        apply_schema_keyword(&mut out, key, val, defs, active_refs, depth);
    }

    finalize_schema_object(&mut out);
    Value::Object(out)
}

fn apply_schema_keyword(
    out: &mut Map<String, Value>,
    key: &str,
    val: &Value,
    defs: &BTreeMap<String, Value>,
    active_refs: &mut HashSet<String>,
    depth: usize,
) {
    match key {
        "type" => {
            if let Some(ty) = normalize_type_field(val) {
                out.insert("type".to_owned(), Value::String(ty));
            }
        }
        "properties" => {
            if let Value::Object(props) = val {
                let mut clean_props = Map::new();
                for (prop_name, prop_schema) in props {
                    clean_props.insert(
                        prop_name.clone(),
                        normalize_node(prop_schema, defs, active_refs, depth + 1),
                    );
                }
                out.insert("properties".to_owned(), Value::Object(clean_props));
            }
        }
        "items" => match val {
            Value::Object(_) => {
                out.insert(
                    "items".to_owned(),
                    normalize_node(val, defs, active_refs, depth + 1),
                );
            }
            Value::Array(tuple_items) => {
                let first = tuple_items.first().map_or_else(
                    || json!({ "type": "string" }),
                    |item| normalize_node(item, defs, active_refs, depth + 1),
                );
                out.insert("items".to_owned(), first);
            }
            _ => {
                out.insert("items".to_owned(), json!({ "type": "string" }));
            }
        },
        "const" => apply_const_field(out, val),
        "enum" => {
            if let Value::Array(items) = val
                && !items.is_empty()
            {
                if items.iter().all(Value::is_string) {
                    out.insert("type".to_owned(), Value::String("string".to_owned()));
                    out.insert("enum".to_owned(), Value::Array(items.clone()));
                } else if let Some(inferred) = infer_json_type(&items[0]) {
                    out.entry("type".to_owned())
                        .or_insert_with(|| Value::String(inferred.to_owned()));
                }
            }
        }
        "required" => {
            if let Value::Array(req) = val {
                let clean: Vec<Value> = req
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| Value::String(s.to_owned()))
                    .collect();
                if !clean.is_empty() {
                    out.insert("required".to_owned(), Value::Array(clean));
                }
            }
        }
        "description" => {
            if let Some(text) = val.as_str() {
                out.insert("description".to_owned(), Value::String(text.to_owned()));
            }
        }
        "format" | "pattern" | "minimum" | "maximum" | "minLength" | "maxLength" | "minItems"
        | "maxItems" => {
            out.insert(key.to_owned(), val.clone());
        }
        _ => {}
    }
}

fn resolve_ref_node(
    ref_ptr: &str,
    siblings: &Map<String, Value>,
    defs: &BTreeMap<String, Value>,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Value {
    let Some(target) = defs.get(ref_ptr) else {
        return json!({ "type": "object" });
    };
    if !active_refs.insert(ref_ptr.to_owned()) {
        return json!({ "type": "object" });
    }
    let mut resolved = normalize_node(target, defs, active_refs, depth + 1);
    active_refs.remove(ref_ptr);

    if let (Value::Object(obj), Some(Value::String(desc))) =
        (&mut resolved, siblings.get("description"))
    {
        obj.insert("description".to_owned(), Value::String(desc.clone()));
    }
    resolved
}

fn collapse_union_variants(
    variants: &[Value],
    parent: &Map<String, Value>,
    defs: &BTreeMap<String, Value>,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Option<Value> {
    let non_null: Vec<&Value> = variants
        .iter()
        .filter(|v| v.get("type").and_then(Value::as_str) != Some("null"))
        .collect();
    let chosen = non_null.first()?;
    let mut resolved = normalize_node(chosen, defs, active_refs, depth + 1);
    if let (Value::Object(obj), Some(Value::String(desc))) =
        (&mut resolved, parent.get("description"))
    {
        obj.entry("description".to_owned())
            .or_insert_with(|| Value::String(desc.clone()));
    }
    Some(resolved)
}

fn merge_all_of(
    all_of: &[Value],
    parent: &Map<String, Value>,
    defs: &BTreeMap<String, Value>,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Option<Value> {
    if all_of.is_empty() {
        return None;
    }
    let mut merged = Map::new();
    let mut merged_props = Map::new();
    let mut merged_req: Vec<String> = Vec::new();
    let mut seen_req = HashSet::new();

    for branch in all_of {
        let normalized = normalize_node(branch, defs, active_refs, depth + 1);
        let Value::Object(obj) = normalized else {
            continue;
        };
        for (k, v) in obj {
            match k.as_str() {
                "properties" => {
                    if let Value::Object(props) = v {
                        merged_props.extend(props);
                    }
                }
                "required" => {
                    if let Value::Array(arr) = v {
                        for item in arr.iter().filter_map(Value::as_str) {
                            if seen_req.insert(item.to_owned()) {
                                merged_req.push(item.to_owned());
                            }
                        }
                    }
                }
                _ => {
                    merged.insert(k, v);
                }
            }
        }
    }
    if !merged_props.is_empty() {
        merged.insert("type".to_owned(), Value::String("object".to_owned()));
        merged.insert("properties".to_owned(), Value::Object(merged_props));
    }
    if !merged_req.is_empty() {
        merged.insert(
            "required".to_owned(),
            Value::Array(merged_req.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(Value::String(desc)) = parent.get("description") {
        merged.insert("description".to_owned(), Value::String(desc.clone()));
    }
    finalize_schema_object(&mut merged);
    Some(Value::Object(merged))
}

fn normalize_type_field(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if s != "null" => Some(s.clone()),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .find(|s| *s != "null")
            .map(str::to_owned),
        _ => None,
    }
}

fn apply_const_field(out: &mut Map<String, Value>, val: &Value) {
    match val {
        Value::String(s) => {
            out.insert("type".to_owned(), Value::String("string".to_owned()));
            out.insert(
                "enum".to_owned(),
                Value::Array(vec![Value::String(s.clone())]),
            );
        }
        other => {
            if let Some(ty) = infer_json_type(other) {
                out.entry("type".to_owned())
                    .or_insert_with(|| Value::String(ty.to_owned()));
            }
        }
    }
}

fn finalize_schema_object(out: &mut Map<String, Value>) {
    if !out.contains_key("type") {
        if out.contains_key("properties") {
            out.insert("type".to_owned(), Value::String("object".to_owned()));
        } else if out.contains_key("items") {
            out.insert("type".to_owned(), Value::String("array".to_owned()));
        } else {
            out.insert("type".to_owned(), Value::String("string".to_owned()));
        }
    }
    if out.get("type").and_then(Value::as_str) == Some("array") && !out.contains_key("items") {
        out.insert("items".to_owned(), json!({ "type": "string" }));
    }
}

fn infer_json_type(val: &Value) -> Option<&'static str> {
    match val {
        Value::Bool(_) => Some("boolean"),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some("integer"),
        Value::Number(_) => Some("number"),
        Value::String(_) => Some("string"),
        Value::Array(_) => Some("array"),
        Value::Object(_) => Some("object"),
        Value::Null => None,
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
