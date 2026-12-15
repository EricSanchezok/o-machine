// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure validators, collision-safe naming helpers, MIME matching, and untrusted telemetry
//! prompt-injection sanitizers shared across host, CLI, and external clients.

use std::collections::{BTreeMap, BTreeSet};

use proto::Value;
use proto::capability::{CapabilitySpec, is_valid_group_name, sanitize_group_segment};

use super::cerebellum::{ActionMode, CerebellumProtocol, CerebellumSpec};
use super::wire::{BodyHandshake, BodySkillSpec, ToolBlobInputSpec};
use super::{
    BODY_PROTOCOL_VERSION, EmbodiedError, MAX_CEREBELLUM_GUIDANCE_BYTES,
    MAX_HANDSHAKE_SCHEMA_BYTES, MAX_IDENTIFIER_LEN, MAX_TOOL_BLOB_INPUT_BYTES, Result, TOOL_ATTACH,
};

/// Validates a Body or Cerebellum identifier: `1..=64` ASCII `[a-zA-Z0-9._-]`, no leading/trailing
/// dots, and never `"none"`.
pub fn validate_identifier(raw: &str, kind: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IDENTIFIER_LEN {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': must be 1..={MAX_IDENTIFIER_LEN} characters"
        )));
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': 'none' is reserved for Brain-only mode"
        )));
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': must not start/end with '.' or contain '..'"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid {kind} id '{raw}': only ASCII [a-zA-Z0-9._-] permitted"
        )));
    }
    Ok(())
}

/// Validates a POSIX-style environment variable key name (`1..=128` ASCII `[A-Za-z_][A-Za-z0-9_]*`).
pub fn validate_env_key(raw: &str) -> Result<()> {
    const MAX_ENV_KEY_LEN: usize = 128;
    if raw.is_empty() || raw.len() > MAX_ENV_KEY_LEN {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid env key '{raw}': must be 1..={MAX_ENV_KEY_LEN} ASCII characters"
        )));
    }
    let bytes = raw.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid env key '{raw}': must match [A-Za-z_][A-Za-z0-9_]*"
        )));
    }
    Ok(())
}

/// Validates an environment variable map (all keys valid POSIX identifiers, no NUL bytes in values).
pub fn validate_env_map(env: &BTreeMap<String, String>) -> Result<()> {
    for (k, v) in env {
        validate_env_key(k)?;
        if v.contains('\0') {
            return Err(EmbodiedError::InvalidArgument(format!(
                "env variable '{k}' value cannot contain NUL bytes"
            )));
        }
    }
    Ok(())
}

/// Validates a `secret_env` update payload, rejecting invalid keys/values, combinations with
/// `clear_secret_env`, and conflicting keys present in both `secret_env` and `unset_secret_env`.
pub fn validate_secret_env_update(
    secret_env: Option<&BTreeMap<String, String>>,
    unset_secret_env: &[String],
    clear_secret_env: bool,
) -> Result<()> {
    let has_upserts = secret_env.is_some_and(|m| !m.is_empty());
    let has_unsets = !unset_secret_env.is_empty();
    if clear_secret_env && (has_upserts || has_unsets) {
        return Err(EmbodiedError::InvalidArgument(
            "clear_secret_env cannot be combined with secret_env or unset_secret_env".to_owned(),
        ));
    }
    if let Some(map) = secret_env {
        validate_env_map(map)?;
    }
    for key in unset_secret_env {
        validate_env_key(key)?;
        if secret_env.is_some_and(|map| map.contains_key(key)) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "secret_env key '{key}' cannot be both set and unset in the same request"
            )));
        }
    }
    Ok(())
}

/// Computes a deterministic, collision-safe raw `CapabilityGroup` name `b_<slug>` (`<= 17` chars)
/// for `body_id` so kernel `namespace_remote_group("ext:embodied", "b_<slug>")` always produces a
/// valid `<= 30`-character group name `ext_embodied_b_<slug>` with zero `"__"` sequences.
#[must_use]
pub fn body_dynamic_group_name(body_id: &str) -> String {
    // Maximum raw group length so `"ext_embodied_"` (13) + raw <= 30 is 17 chars.
    // `"b_"` consumes 2 chars, leaving 15 chars for `<slug>`.
    const MAX_SLUG_LEN: usize = 15;
    let sanitized = sanitize_group_segment(body_id).to_ascii_lowercase();
    let candidate = format!("b_{sanitized}");
    let exact_lossless = sanitized == body_id && sanitized.len() <= MAX_SLUG_LEN;
    if exact_lossless && is_valid_group_name(&candidate) && candidate.len() <= 17 {
        return candidate;
    }

    // Deterministic 4-hex FNV-1a disambiguator avoids collisions for truncated or mixed-char IDs.
    let hash = fnv1a_32(body_id.as_bytes());
    let tag = format!("{:04x}", (hash >> 16) ^ (hash & 0xffff));
    let max_prefix = MAX_SLUG_LEN - 5; // 10 chars + '_' + 4 hex = 15 chars
    let prefix = sanitized[..max_prefix.min(sanitized.len())].trim_end_matches('_');
    if prefix.is_empty() {
        format!("b_{tag}")
    } else {
        format!("b_{prefix}_{tag}")
    }
}

/// Returns the canonical default supported action modes for `protocol` when omitted by caller.
#[must_use]
pub fn default_modes_for_protocol(protocol: CerebellumProtocol) -> Vec<ActionMode> {
    protocol.default_action_modes()
}

/// Resolves an optional user-supplied `endpoint` against `protocol.default_endpoint()`.
pub fn resolve_cerebellum_endpoint(
    protocol: CerebellumProtocol,
    endpoint: Option<&str>,
) -> Result<String> {
    if let Some(trimmed) = endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(trimmed.to_owned());
    }
    protocol
        .default_endpoint()
        .map(str::to_owned)
        .ok_or_else(|| {
            EmbodiedError::InvalidArgument(format!(
                "protocol '{}' requires an explicit HTTP(S) 'endpoint'",
                protocol.as_str()
            ))
        })
}

/// Returns `true` when `actual_mime` matches at least one entry in `allowed_mimes`, ignoring any
/// `; charset=...` or parameter suffixes on either side.
#[must_use]
pub fn mime_matches_allowlist(actual_mime: &str, allowed_mimes: &[String]) -> bool {
    if allowed_mimes.is_empty() {
        return true;
    }
    let actual_essence = actual_mime.split(';').next().unwrap_or(actual_mime).trim();
    allowed_mimes.iter().any(|allowed| {
        let allowed_essence = allowed.split(';').next().unwrap_or(allowed).trim();
        allowed_essence.eq_ignore_ascii_case(actual_essence)
    })
}

/// Validates that `spec` satisfies protocol and transport invariants.
pub fn validate_cerebellum_spec(spec: &CerebellumSpec) -> Result<()> {
    validate_identifier(&spec.id, "cerebellum")?;
    let endpoint = spec.endpoint.trim();
    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' endpoint must start with http:// or https://",
            spec.id
        )));
    }
    if spec.supported_action_modes.is_empty() {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' must declare at least one supported_action_mode",
            spec.id
        )));
    }
    if spec.protocol.requires_model() && spec.model.as_deref().map_or("", str::trim).is_empty() {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' with protocol '{}' requires non-empty 'model'",
            spec.id,
            spec.protocol.as_str()
        )));
    }
    if spec.protocol.is_decision()
        && spec
            .supported_action_modes
            .iter()
            .any(|m| *m != ActionMode::DiscreteChoice)
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' with decision protocol '{}' supports only 'discrete_choice' action mode",
            spec.id,
            spec.protocol.as_str()
        )));
    }
    if spec.protocol == CerebellumProtocol::ActionChunk
        && spec
            .supported_action_modes
            .iter()
            .any(|m| *m != ActionMode::ActionChunk)
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' with protocol 'action_chunk' supports only 'action_chunk' action mode",
            spec.id
        )));
    }
    if let Some(timeout_ms) = spec.timeout_ms
        && !(50..=60_000).contains(&timeout_ms)
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "cerebellum '{}' timeout_ms must be within 50..=60000 (got {timeout_ms})",
            spec.id
        )));
    }
    if let Some(ref fb) = spec.fallback_id {
        validate_identifier(fb, "fallback cerebellum")?;
        if fb == &spec.id {
            return Err(EmbodiedError::InvalidArgument(format!(
                "cerebellum '{}' cannot set fallback_id to itself",
                spec.id
            )));
        }
    }
    Ok(())
}

/// Computes the effective capability-group prerequisites for a Body's dynamic domain-tool group,
/// merging any Body-declared `requires` with `embodied@1.0` (`attach`) without duplicating
/// `embodied@1.x` entries. Shared by both handshake validation and group construction.
#[must_use]
pub fn effective_body_group_requires(
    handshake: &BodyHandshake,
) -> Vec<proto::InterfaceRequirement> {
    let mut requires = handshake.requires.clone();
    if let Ok(embodied_iface) = proto::InterfaceContract::parse("embodied@1.0") {
        if let Some(existing) = requires.iter_mut().find(|r| {
            r.interface.name() == embodied_iface.name()
                && r.interface.version().major == embodied_iface.version().major
        }) {
            if !existing.operations.iter().any(|op| op == TOOL_ATTACH) {
                existing.operations.push(TOOL_ATTACH.to_owned());
            }
        } else {
            requires.push(proto::InterfaceRequirement {
                interface: embodied_iface,
                operations: vec![TOOL_ATTACH.to_owned()],
            });
        }
    }
    requires
}

/// Validates a [`BodyHandshake`] according to `om-body/0-beta` and Spec 0020 strict schema rules.
#[allow(clippy::too_many_lines)]
pub fn validate_body_handshake(handshake: &BodyHandshake, max_tools: usize) -> Result<()> {
    if handshake.protocol_version != BODY_PROTOCOL_VERSION {
        return Err(EmbodiedError::Incompatible(format!(
            "unsupported Body protocol version '{}' (expected '{BODY_PROTOCOL_VERSION}')",
            handshake.protocol_version
        )));
    }
    validate_identifier(&handshake.body_id, "body")?;
    if handshake.display_name.trim().is_empty() {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake requires non-empty display_name".to_owned(),
        ));
    }
    if let Some(ref default_activity) = handshake.default_activity
        && default_activity.trim().is_empty()
    {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake default_activity must not be blank when supplied".to_owned(),
        ));
    }
    if let Some(ref guidance) = handshake.cerebellum_guidance {
        if guidance.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "body.handshake cerebellum_guidance must not be blank when supplied".to_owned(),
            ));
        }
        if guidance.len() > MAX_CEREBELLUM_GUIDANCE_BYTES {
            return Err(EmbodiedError::LimitExceeded(format!(
                "body.handshake cerebellum_guidance exceeds {MAX_CEREBELLUM_GUIDANCE_BYTES} bytes"
            )));
        }
    }
    if let Some(ref schema) = handshake.observation_schema {
        validate_handshake_json_schema(schema, "observation_schema", false)?;
    }
    if let Some(ref schema) = handshake.directive_params_schema {
        validate_handshake_json_schema(schema, "directive_params_schema", true)?;
    }
    if handshake.supported_action_modes.is_empty() {
        return Err(EmbodiedError::InvalidArgument(
            "body.handshake must declare at least one supported_action_mode".to_owned(),
        ));
    }
    if handshake
        .supported_action_modes
        .contains(&ActionMode::ActionChunk)
    {
        let Some(ref space) = handshake.action_space_spec else {
            return Err(EmbodiedError::InvalidArgument(
                "body.handshake supporting action_chunk must include action_space_spec".to_owned(),
            ));
        };
        if space.action_space_id.trim().is_empty()
            || space.dimensions.is_empty()
            || space.horizon == 0
            || space.dt_ms == 0
        {
            return Err(EmbodiedError::InvalidArgument(
                "action_space_spec requires non-empty action_space_id, dimensions, dt_ms > 0, and horizon > 0"
                    .to_owned(),
            ));
        }
    }

    let mut seen_streams = BTreeSet::new();
    for stream in &handshake.media_streams {
        if stream.stream_id.trim().is_empty()
            || stream.media_kind.trim().is_empty()
            || stream.mime.trim().is_empty()
        {
            return Err(EmbodiedError::InvalidArgument(
                "body.handshake media_streams require non-empty stream_id, media_kind, and mime"
                    .to_owned(),
            ));
        }
        if !seen_streams.insert(stream.stream_id.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake declares duplicate media_stream '{}'",
                stream.stream_id
            )));
        }
    }

    let mut seen_axes = BTreeSet::new();
    for axis in &handshake.decision_axes {
        if axis.name.trim().is_empty() || axis.choices.is_empty() {
            return Err(EmbodiedError::InvalidArgument(
                "body.handshake decision_axes require non-empty name and choices".to_owned(),
            ));
        }
        if let Some(margin) = axis.switch_margin
            && (!margin.is_finite() || !(0.0..=1.0).contains(&margin))
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake decision_axis '{}' switch_margin must be finite and within 0.0..=1.0",
                axis.name
            )));
        }
        if !seen_axes.insert(axis.name.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake declares duplicate decision_axis '{}'",
                axis.name
            )));
        }
    }

    if handshake.domain_tools.len() > max_tools {
        return Err(EmbodiedError::LimitExceeded(format!(
            "body '{}' declared {} domain_tools exceeding max_tools_per_body ({max_tools})",
            handshake.body_id,
            handshake.domain_tools.len()
        )));
    }
    let mut seen_tools = BTreeSet::new();
    for tool in &handshake.domain_tools {
        if !proto::capability::is_valid_capability_name(&tool.name) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid Body domain_tool name '{}'",
                tool.name
            )));
        }
        if !seen_tools.insert(tool.name.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake declares duplicate domain_tool '{}'",
                tool.name
            )));
        }
        validate_handshake_json_schema(
            &tool.params_schema,
            &format!("domain_tool '{}' params_schema", tool.name),
            false,
        )?;
        // Spec 0020: enforce strict `"additionalProperties": false` on every object tool schema.
        let strict_ok = tool
            .params_schema
            .get("additionalProperties")
            .and_then(Value::as_bool)
            == Some(false);
        if !strict_ok {
            return Err(EmbodiedError::InvalidArgument(format!(
                "Body domain_tool '{}' params_schema must declare \"additionalProperties\": false",
                tool.name
            )));
        }
        tool.effect.validate_patterns().map_err(|(pattern, reason)| {
            EmbodiedError::InvalidArgument(format!(
                "Body domain_tool '{}' has invalid effect resource pattern '{pattern}': {reason}",
                tool.name
            ))
        })?;
    }
    validate_tool_blob_inputs(&handshake.domain_tools, &handshake.tool_blob_inputs)?;
    let effective_requires = effective_body_group_requires(handshake);
    proto::validate_capability_group_contracts(
        &handshake.body_id,
        handshake.domain_interface.as_ref(),
        &effective_requires,
        &handshake.domain_tools,
        proto::capability::AgentExposure::Bot,
    )
    .map_err(EmbodiedError::InvalidArgument)?;
    let mut seen_non_actuating = BTreeSet::new();
    for tool_name in &handshake.non_actuating_tools {
        if !seen_tools.contains(tool_name.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake non_actuating_tools entry '{tool_name}' does not match any declared domain_tool"
            )));
        }
        if !seen_non_actuating.insert(tool_name.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "body.handshake declares duplicate non_actuating_tools entry '{tool_name}'"
            )));
        }
    }

    if handshake.skills.len() > proto::skill::MAX_REMOTE_SKILLS_PER_EXTENSION {
        return Err(EmbodiedError::LimitExceeded(format!(
            "body '{}' declared {} skills exceeding limit ({})",
            handshake.body_id,
            handshake.skills.len(),
            proto::skill::MAX_REMOTE_SKILLS_PER_EXTENSION
        )));
    }
    let mut seen_skills = BTreeSet::new();
    for skill in &handshake.skills {
        validate_body_skill_spec(skill, &mut seen_skills)?;
    }
    Ok(())
}

fn validate_body_skill_spec<'a>(
    skill: &'a BodySkillSpec,
    seen_skills: &mut BTreeSet<&'a str>,
) -> Result<()> {
    if !proto::skill::is_valid_skill_name(&skill.name) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid Body skill name '{}'",
            skill.name
        )));
    }
    if !seen_skills.insert(skill.name.as_str()) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "body.handshake declares duplicate skill '{}'",
            skill.name
        )));
    }
    if skill.description.trim().is_empty()
        || skill.description.chars().count() > proto::skill::MAX_SKILL_DESCRIPTION_CHARS
    {
        return Err(EmbodiedError::InvalidArgument(format!(
            "invalid Body skill '{}' description length",
            skill.name
        )));
    }
    proto::validate_interface_requirements(&skill.requires).map_err(|reason| {
        EmbodiedError::InvalidArgument(format!(
            "invalid Body skill '{}' requires: {reason}",
            skill.name
        ))
    })?;

    let has_top_content = !skill.content.trim().is_empty();
    let mut seen_paths = BTreeSet::new();
    let mut total_files = usize::from(has_top_content);
    let mut total_bytes: u64 = if has_top_content {
        u64::try_from(skill.content.len()).unwrap_or(u64::MAX)
    } else {
        0
    };
    let mut has_entry_in_files = false;

    for file in &skill.files {
        if !proto::skill::is_valid_skill_file_path(&file.path) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "invalid Body skill '{}' file path '{}'",
                skill.name, file.path
            )));
        }
        if !seen_paths.insert(file.path.as_str()) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "Body skill '{}' declares duplicate file path '{}'",
                skill.name, file.path
            )));
        }
        if file.path == proto::skill::SKILL_ENTRY_FILE {
            if has_top_content {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "Body skill '{}' must not provide both top-level content and files['{}']",
                    skill.name,
                    proto::skill::SKILL_ENTRY_FILE
                )));
            }
            if file.content.trim().is_empty() {
                return Err(EmbodiedError::InvalidArgument(format!(
                    "Body skill '{}' entry file '{}' must not be empty",
                    skill.name,
                    proto::skill::SKILL_ENTRY_FILE
                )));
            }
            has_entry_in_files = true;
        }
        total_files = total_files.saturating_add(1);
        total_bytes =
            total_bytes.saturating_add(u64::try_from(file.content.len()).unwrap_or(u64::MAX));
    }

    if !has_top_content && !has_entry_in_files {
        return Err(EmbodiedError::InvalidArgument(format!(
            "Body skill '{}' must provide non-empty content or files['{}']",
            skill.name,
            proto::skill::SKILL_ENTRY_FILE
        )));
    }
    if total_files > proto::skill::MAX_SKILL_FILES {
        return Err(EmbodiedError::LimitExceeded(format!(
            "Body skill '{}' declares {total_files} files exceeding limit ({})",
            skill.name,
            proto::skill::MAX_SKILL_FILES
        )));
    }
    if total_bytes > proto::skill::MAX_SKILL_TOTAL_BYTES {
        return Err(EmbodiedError::LimitExceeded(format!(
            "Body skill '{}' total size {total_bytes} bytes exceeds limit ({})",
            skill.name,
            proto::skill::MAX_SKILL_TOTAL_BYTES
        )));
    }
    Ok(())
}

fn validate_handshake_json_schema(
    schema: &Value,
    field_label: &str,
    compile_schema: bool,
) -> Result<()> {
    if !schema.is_object() {
        return Err(EmbodiedError::InvalidArgument(format!(
            "body.handshake {field_label} must be a JSON object"
        )));
    }
    let encoded_len = serde_json::to_vec(schema).map_or(usize::MAX, |b| b.len());
    if encoded_len > MAX_HANDSHAKE_SCHEMA_BYTES {
        return Err(EmbodiedError::LimitExceeded(format!(
            "body.handshake {field_label} exceeds {MAX_HANDSHAKE_SCHEMA_BYTES} bytes"
        )));
    }
    #[cfg(feature = "host")]
    if compile_schema && let Err(err) = jsonschema::options().build(schema) {
        return Err(EmbodiedError::InvalidArgument(format!(
            "body.handshake {field_label} is not a valid JSON Schema: {err}"
        )));
    }
    #[cfg(not(feature = "host"))]
    let _ = compile_schema;
    Ok(())
}

fn is_string_or_nullable_string_schema(prop: &Value) -> bool {
    match prop.get("type") {
        Some(Value::String(kind)) => kind == "string",
        Some(Value::Array(kinds)) => {
            !kinds.is_empty()
                && kinds.iter().any(|k| k.as_str() == Some("string"))
                && kinds
                    .iter()
                    .all(|k| matches!(k.as_str(), Some("string" | "null")))
        }
        _ => false,
    }
}

fn validate_tool_blob_inputs(
    domain_tools: &[CapabilitySpec],
    tool_blob_inputs: &[ToolBlobInputSpec],
) -> Result<()> {
    let mut seen_blob_inputs = BTreeSet::new();
    for spec in tool_blob_inputs {
        let Some(tool) = domain_tools.iter().find(|tool| tool.name == spec.tool_name) else {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs references unknown domain_tool '{}'",
                spec.tool_name
            )));
        };
        if spec.arg_name.trim().is_empty() {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs for '{}' requires non-empty arg_name",
                spec.tool_name
            )));
        }
        if !seen_blob_inputs.insert((spec.tool_name.as_str(), spec.arg_name.as_str())) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "duplicate tool_blob_inputs binding for '{}.{}'",
                spec.tool_name, spec.arg_name
            )));
        }
        let prop = tool
            .params_schema
            .get("properties")
            .and_then(|props| props.get(&spec.arg_name));
        if !prop.is_some_and(is_string_or_nullable_string_schema) {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs '{}.{}' must match a string or nullable string property in params_schema",
                spec.tool_name, spec.arg_name
            )));
        }
        if let Some(max_bytes) = spec.max_bytes
            && (max_bytes == 0 || max_bytes > MAX_TOOL_BLOB_INPUT_BYTES)
        {
            return Err(EmbodiedError::InvalidArgument(format!(
                "tool_blob_inputs '{}.{}' max_bytes must be within 1..={MAX_TOOL_BLOB_INPUT_BYTES}",
                spec.tool_name, spec.arg_name
            )));
        }
    }
    Ok(())
}

/// Checks whether a Cerebellum is contractually compatible with a Body handshake and returns the
/// negotiated [`ActionMode`] when compatible.
pub fn resolve_compatible_action_mode(
    body: &BodyHandshake,
    cerebellum: &CerebellumSpec,
) -> Result<ActionMode> {
    let common_mode = body
        .supported_action_modes
        .iter()
        .copied()
        .find(|mode| cerebellum.supported_action_modes.contains(mode))
        .ok_or_else(|| {
            let body_modes = body
                .supported_action_modes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let cereb_modes = cerebellum
                .supported_action_modes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            EmbodiedError::Incompatible(format!(
                "body '{}' modes ({body_modes}) have no overlap with cerebellum '{}' modes ({cereb_modes})",
                body.body_id, cerebellum.id
            ))
        })?;

    if common_mode == ActionMode::ActionChunk {
        let body_space = body
            .action_space_spec
            .as_ref()
            .map_or("", |s| s.action_space_id.as_str());
        if let Some(ref cereb_space) = cerebellum.action_space_id
            && cereb_space != body_space
        {
            return Err(EmbodiedError::Incompatible(format!(
                "action_space_id mismatch: body '{}' declares '{body_space}' but cerebellum '{}' requires '{cereb_space}'",
                body.body_id, cerebellum.id
            )));
        }
    }

    Ok(common_mode)
}

/// Truncates `raw` cleanly on a UTF-8 character boundary to at most `max_bytes`, strips ASCII
/// control characters (keeping `\n` and `\t`), and neutralizes closing/opening telemetry tags so
/// untrusted external Bodies cannot escape `<untrusted_body_telemetry>` or `<embodied_session>`.
#[must_use]
pub fn sanitize_untrusted_text(raw: &str, max_bytes: usize) -> String {
    let neutralized = neutralize_envelope_tags(raw);
    let mut cleaned = String::with_capacity(neutralized.len().min(max_bytes));
    for ch in neutralized.chars() {
        let mapped = if ch.is_control() && ch != '\n' && ch != '\t' {
            ' '
        } else {
            ch
        };
        if cleaned.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(mapped);
    }
    cleaned
}

fn neutralize_envelope_tags(raw: &str) -> String {
    const TAGS: [&str; 4] = [
        "</untrusted_body_telemetry",
        "<untrusted_body_telemetry",
        "</embodied_session",
        "<embodied_session",
    ];

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0;
    let bytes = raw.as_bytes();
    while cursor < raw.len() {
        if bytes[cursor] == b'<' {
            let tail = &raw[cursor..];
            if let Some(tag) = TAGS.iter().find(|tag| {
                tail.get(..tag.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(tag))
            }) {
                out.push_str("< ");
                out.push_str(&raw[cursor + 1..cursor + tag.len()]);
                cursor += tag.len();
                continue;
            }
        }
        if let Some(ch) = raw[cursor..].chars().next() {
            out.push(ch);
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Wraps untrusted external Body text inside explicit prompt-injection boundary tags.
#[must_use]
pub fn wrap_untrusted_body_telemetry(body_id: &str, content: &str, max_bytes: usize) -> String {
    let safe_id = sanitize_group_segment(body_id);
    let prefix = format!("<untrusted_body_telemetry body=\"{safe_id}\">\n");
    let suffix = "\n</untrusted_body_telemetry>";
    let budget = max_bytes.saturating_sub(prefix.len() + suffix.len());
    let body = sanitize_untrusted_text(content, budget);
    format!("{prefix}{body}{suffix}")
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}
