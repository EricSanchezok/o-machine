// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, zero-host-dependency declarative Control Plane (`control.list`) and Signal Bus
//! (`signal.list`) catalog schemas for `om-ext-embodied`.

use proto::signal::SignalSpec;
use proto::{ControlActionSpec, ControlServiceSpec, Value};
use serde_json::json;

use super::{
    CONTROL_BODY_BIND_CEREBELLUM, CONTROL_BODY_GET, CONTROL_BODY_LIST, CONTROL_BODY_LOCK,
    CONTROL_BODY_PATCH, CONTROL_BODY_REMOVE, CONTROL_BODY_SENSE, CONTROL_BODY_SET_ENABLED,
    CONTROL_BODY_TOKEN_CREATE, CONTROL_BODY_TOKEN_REVOKE, CONTROL_BODY_UNLOCK, CONTROL_BODY_UPSERT,
    CONTROL_CEREBELLUM_CATALOG, CONTROL_CEREBELLUM_DISCOVER_MODELS, CONTROL_CEREBELLUM_GET,
    CONTROL_CEREBELLUM_LIST, CONTROL_CEREBELLUM_PATCH, CONTROL_CEREBELLUM_REMOVE,
    CONTROL_CEREBELLUM_TEST, CONTROL_CEREBELLUM_UPSERT, CONTROL_SESSION_DETACH,
    CONTROL_SESSION_EMERGENCY_STOP, CONTROL_SESSION_INSPECT, CONTROL_SESSION_LIST,
    CONTROL_SESSION_TRACE, CONTROL_STATUS, CONTROL_TEST_CONFIG, CerebellumProtocol,
    EMBODIED_CONTROL_NAMESPACE, MAX_IDENTIFIER_LEN, SIGNAL_SUFFIX_BODY_OFFLINE,
    SIGNAL_SUFFIX_BODY_ONLINE, SIGNAL_SUFFIX_REGISTRY_CHANGED, SIGNAL_SUFFIX_SESSION_CHANGED,
    SIGNAL_SUFFIX_SESSION_EMERGENCY, SIGNAL_SUFFIX_SESSION_ESCALATED,
    SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED, signal_name,
};

fn empty_object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn id_prop(desc: &str) -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_IDENTIFIER_LEN,
        "description": desc
    })
}

fn nullable_string_prop(desc: &str) -> Value {
    json!({
        "type": ["string", "null"],
        "description": desc
    })
}

fn protocol_enum() -> Value {
    Value::Array(
        CerebellumProtocol::ALL
            .iter()
            .map(|p| Value::String(p.as_str().to_owned()))
            .collect(),
    )
}

fn action_mode_enum() -> Value {
    json!(["discrete_choice", "structured_command", "action_chunk"])
}

fn reasoning_effort_enum() -> Value {
    json!(["off", "low", "medium", "high", "max"])
}

fn session_state_enum() -> Value {
    json!([
        "detached",
        "safety_locked",
        "ready_idle",
        "cerebellum_active",
        "brain_tool_active",
        "emergency_hold",
        "paused_by_human"
    ])
}

fn transport_schema() -> Value {
    json!({
        "type": "object",
        "required": ["kind"],
        "properties": {
            "kind": { "type": "string", "enum": ["reverse_ws", "stdio", "forward_ws"], "description": "Body transport driver." },
            "command": { "type": "string", "minLength": 1, "description": "Executable path/name (required for kind='stdio')." },
            "args": { "type": "array", "items": { "type": "string", "description": "Subprocess CLI argument." }, "description": "Command-line arguments for kind='stdio'." },
            "cwd": { "type": "string", "description": "Optional working directory for kind='stdio'." },
            "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional non-secret environment variables for kind='stdio'." },
            "url": { "type": "string", "minLength": 1, "description": "Target ws:// or wss:// URL (required for kind='forward_ws')." }
        },
        "additionalProperties": false,
        "description": "Transport specification connecting oms-ext-embodied with the Body Adapter."
    })
}

fn hysteresis_hint_schema(nullable: bool) -> Value {
    json!({
        "type": if nullable { json!(["object", "null"]) } else { json!("object") },
        "properties": {
            "switch_margin": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "Probability margin required to switch interruptible actions during min_commit_ms." },
            "min_commit_ms": { "type": "integer", "minimum": 0, "description": "Minimum action commitment window in milliseconds." }
        },
        "additionalProperties": false,
        "description": "Optional discrete action hysteresis overrides."
    })
}

fn body_id_schema(desc: &str) -> Value {
    json!({
        "type": "object",
        "required": ["body_id"],
        "properties": {
            "body_id": id_prop(desc)
        },
        "additionalProperties": false
    })
}

fn cerebellum_id_schema(desc: &str) -> Value {
    json!({
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": id_prop(desc)
        },
        "additionalProperties": false
    })
}

fn safety_lock_schema() -> Value {
    json!({
        "type": "object",
        "required": ["body_id"],
        "properties": {
            "body_id": id_prop("Target Body identifier."),
            "reason": { "type": "string", "description": "Optional audit reason recorded in logs and safety_lock_changed signal." }
        },
        "additionalProperties": false
    })
}

fn list_filter_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "online": { "type": "boolean", "description": "Optional live connection filter (true = online only, false = offline only)." },
            "state": { "type": "string", "enum": session_state_enum(), "description": "Optional session state machine phase filter." },
            "bot_id": { "type": "string", "minLength": 1, "description": "Optional bound specialist BotId filter." }
        },
        "additionalProperties": false
    })
}

fn body_list_filter_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "online": { "type": "boolean", "description": "Optional live connection filter (true = online only, false = offline only)." },
            "enabled": { "type": "boolean", "description": "Optional enabled toggle filter (true = enabled only, false = disabled only)." },
            "state": { "type": "string", "enum": session_state_enum(), "description": "Optional session state machine phase filter." },
            "bot_id": { "type": "string", "minLength": 1, "description": "Optional bound specialist BotId filter." }
        },
        "additionalProperties": false
    })
}

/// Builds the complete self-described [`ControlServiceSpec`] (27 actions, `interface = "embodied@1.0"`)
/// for the given Control Plane `namespace`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn control_service_spec(namespace: &str) -> ControlServiceSpec {
    let mut spec = ControlServiceSpec::new(namespace)
        .with_description(
            "Universal real-time embodied dual-brain runtime: remote Cerebellum registry, external Body lifecycle, visual sensing, safety lock, and live session telemetry/emergency stop",
        )
        .with_actions(vec![
            ControlActionSpec::new(
                CONTROL_STATUS,
                "Inspect embodied runtime health, namespace, config revision, Reverse-WS bind address, and registry/session counts",
            )
            .with_input_schema(empty_object_schema()),
            ControlActionSpec::new(
                CONTROL_TEST_CONFIG,
                "Validate declarative runtime configuration, Reverse-WS listener bind, vault readiness, and registry diagnostics (backs ext.config.test and om embodied doctor)",
            )
            .with_input_schema(empty_object_schema()),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_CATALOG,
                "Return built-in Cerebellum protocol descriptors, default endpoints/headers/env vars, and curated recommended decision models",
            )
            .with_input_schema(empty_object_schema()),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_DISCOVER_MODELS,
                "Fetch live decision models (pricing, modalities, context window) from a supported multi-model gateway such as OpenRouter Decisions",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["protocol"],
                "properties": {
                    "protocol": { "type": "string", "enum": protocol_enum(), "description": "Target protocol supporting live discovery (e.g. 'openrouter_decisions')." },
                    "endpoint": { "type": "string", "minLength": 1, "description": "Optional custom gateway URL (operator Control actor only)." },
                    "query": { "type": "string", "description": "Optional case-insensitive substring filter over model ID or name." },
                    "vision_only": { "type": "boolean", "default": false, "description": "Only return models supporting image inputs." },
                    "free_only": { "type": "boolean", "default": false, "description": "Only return free-tier ($0) models." },
                    "refresh": { "type": "boolean", "default": false, "description": "Bypass the in-memory TTL cache and fetch freshly." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_LIST,
                "List registered remote Cerebellum endpoints and mode defaults with optional protocol/action_mode filters",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "protocol": { "type": "string", "enum": protocol_enum(), "description": "Optional wire protocol filter." },
                    "action_mode": { "type": "string", "enum": action_mode_enum(), "description": "Optional supported ActionMode filter." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_GET,
                "Inspect one registered remote Cerebellum endpoint and live circuit-breaker metrics by id",
            )
            .with_input_schema(cerebellum_id_schema("Target Cerebellum identifier.")),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_UPSERT,
                "Register or replace a remote Cerebellum API endpoint and optional vault-encrypted API key",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["id", "protocol"],
                "properties": {
                    "id": id_prop("Unique Cerebellum identifier."),
                    "display_name": { "type": "string", "description": "Optional human-friendly display name." },
                    "protocol": { "type": "string", "enum": protocol_enum(), "description": "Remote wire protocol driver." },
                    "endpoint": { "type": "string", "minLength": 1, "description": "Optional HTTP(S) endpoint URL (defaults to canonical vendor URL when available)." },
                    "model": { "type": "string", "description": "Model identifier (required for openrouter_decisions and open_ai_chat; optional for direct vendor decision protocols)." },
                    "supported_action_modes": { "type": "array", "items": { "type": "string", "enum": action_mode_enum(), "description": "Supported ActionMode." }, "description": "Supported action modes (defaults from protocol when empty)." },
                    "supports_vision": { "type": "boolean", "default": false, "description": "Whether this endpoint accepts visual/media frames." },
                    "action_space_id": { "type": "string", "description": "Optional continuous action space identifier." },
                    "stateful_session": { "type": "boolean", "default": false, "description": "Whether the endpoint maintains stateful session_id + /reset." },
                    "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 60000, "description": "Optional per-request HTTP timeout override in milliseconds (50..=60000)." },
                    "max_tokens": { "type": "integer", "minimum": 1, "description": "Optional max_tokens cap for open_ai_chat." },
                    "reasoning_effort": { "type": "string", "enum": reasoning_effort_enum(), "description": "Optional normalized reasoning_effort hint." },
                    "fallback_id": id_prop("Optional registered fallback Cerebellum ID."),
                    "api_key": { "type": "string", "description": "Write-only API key stored encrypted in EmbodiedVault (never echoed)." },
                    "clear_api_key": { "type": "boolean", "default": false, "description": "Delete any stored API key from EmbodiedVault." },
                    "auth_header_name": { "type": "string", "description": "Optional custom auth header name (overrides protocol default header)." },
                    "extra": { "type": "object", "description": "Optional non-secret protocol options (e.g. OpenRouter 'provider' routing preferences, Gemini image 'resolution', or open_ai_chat body fields)." },
                    "set_default_for_mode": { "type": "string", "enum": action_mode_enum(), "description": "Optional ActionMode to bind this Cerebellum as global default for." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_PATCH,
                "Partially update an existing remote Cerebellum endpoint while preserving omitted fields (pass null to clear nullable fields)",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": id_prop("Existing Cerebellum identifier."),
                    "protocol": { "type": "string", "enum": protocol_enum(), "description": "Optional replacement wire protocol driver." },
                    "display_name": nullable_string_prop("Replace or clear (null) display_name."),
                    "endpoint": { "type": "string", "minLength": 1, "description": "Replacement HTTP(S) endpoint URL." },
                    "model": nullable_string_prop("Replace or clear (null) model identifier."),
                    "supported_action_modes": { "type": "array", "items": { "type": "string", "enum": action_mode_enum(), "description": "Supported ActionMode." }, "description": "Replacement supported action modes." },
                    "supports_vision": { "type": "boolean", "description": "Update vision capability flag." },
                    "action_space_id": nullable_string_prop("Replace or clear (null) action_space_id."),
                    "stateful_session": { "type": "boolean", "description": "Update stateful_session toggle." },
                    "timeout_ms": { "type": ["integer", "null"], "minimum": 50, "maximum": 60000, "description": "Replace or clear (null) per-request timeout_ms (50..=60000)." },
                    "max_tokens": { "type": ["integer", "null"], "minimum": 1, "description": "Replace or clear (null) max_tokens cap." },
                    "reasoning_effort": { "type": ["string", "null"], "enum": ["off", "low", "medium", "high", "max", null], "description": "Replace or clear (null) normalized reasoning_effort." },
                    "fallback_id": nullable_string_prop("Replace or clear (null) fallback Cerebellum ID."),
                    "api_key": { "type": "string", "description": "Write-only replacement API key stored in EmbodiedVault." },
                    "clear_api_key": { "type": "boolean", "default": false, "description": "Clear any stored API key from EmbodiedVault." },
                    "auth_header_name": nullable_string_prop("Replace or clear (null) custom auth header name."),
                    "extra": { "type": "object", "description": "Partial extra key updates (non-null upserts key, null deletes key)." },
                    "set_default_for_mode": { "type": "string", "enum": action_mode_enum(), "description": "Optional ActionMode to promote this Cerebellum as global default for." },
                    "clear_default_for_mode": { "type": "string", "enum": action_mode_enum(), "description": "Optional ActionMode whose global default binding should be cleared." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_REMOVE,
                "Remove a registered remote Cerebellum and its encrypted vault secret",
            )
            .with_input_schema(cerebellum_id_schema("Target Cerebellum identifier.")),
            ControlActionSpec::new(
                CONTROL_CEREBELLUM_TEST,
                "Probe live connectivity and latency of either a saved Cerebellum (id, resetting its circuit breaker on pass) or an unsaved draft config (draft)",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "id": id_prop("Saved Cerebellum identifier to probe (mutually exclusive with draft)."),
                    "draft": {
                        "type": "object",
                        "required": ["protocol"],
                        "properties": {
                            "protocol": { "type": "string", "enum": protocol_enum(), "description": "Wire protocol driver to test." },
                            "endpoint": { "type": "string", "minLength": 1, "description": "Optional HTTP(S) endpoint URL (defaults from protocol when available)." },
                            "model": { "type": "string", "description": "Model identifier (required for openrouter_decisions and open_ai_chat)." },
                            "supported_action_modes": { "type": "array", "items": { "type": "string", "enum": action_mode_enum(), "description": "Supported ActionMode." }, "description": "Optional supported action modes." },
                            "supports_vision": { "type": "boolean", "default": false, "description": "Whether the draft endpoint accepts visual frames." },
                            "action_space_id": { "type": "string", "description": "Optional continuous action space identifier." },
                            "stateful_session": { "type": "boolean", "default": false, "description": "Optional stateful session toggle." },
                            "timeout_ms": { "type": "integer", "minimum": 50, "maximum": 60000, "description": "Optional probe timeout in milliseconds." },
                            "max_tokens": { "type": "integer", "minimum": 1, "description": "Optional max_tokens cap for open_ai_chat." },
                            "reasoning_effort": { "type": "string", "enum": reasoning_effort_enum(), "description": "Optional reasoning_effort hint." },
                            "api_key": { "type": "string", "description": "Ephemeral plaintext API key for this probe (never persisted)." },
                            "reuse_secret_from_id": id_prop("Optional saved Cerebellum ID whose encrypted vault key is reused for this probe."),
                            "auth_header_name": { "type": "string", "description": "Optional custom auth header name." },
                            "extra": { "type": "object", "description": "Optional non-secret protocol options." }
                        },
                        "additionalProperties": false,
                        "description": "Unsaved draft Cerebellum configuration to probe before saving."
                    }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_BODY_LIST,
                "List registered Bodies with live connectivity, handshake metadata, and session state (with optional filters)",
            )
            .with_input_schema(body_list_filter_schema()),
            ControlActionSpec::new(
                CONTROL_BODY_GET,
                "Inspect one registered Body together with live handshake metadata and session snapshot",
            )
            .with_input_schema(body_id_schema("Target Body identifier.")),
            ControlActionSpec::new(
                CONTROL_BODY_UPSERT,
                "Register or replace an external Body Adapter entry, transport configuration, and optional vault-encrypted stdio secret_env",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Unique Body identifier."),
                    "display_name": { "type": "string", "description": "Optional human-friendly display name." },
                    "transport": transport_schema(),
                    "enabled": { "type": "boolean", "default": true, "description": "Whether this Body is enabled (false keeps config/secrets stored without spawning or accepting connections)." },
                    "secret_env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Write-only secret environment variables for kind='stdio' stored encrypted in EmbodiedVault (never echoed)." },
                    "clear_secret_env": { "type": "boolean", "default": false, "description": "Delete any stored stdio secret environment variables from EmbodiedVault." },
                    "default_cerebellum_id": id_prop("Optional default remote Cerebellum ID."),
                    "cerebellum_disabled": { "type": "boolean", "default": false, "description": "Explicitly run this Body in Brain-only mode." },
                    "force_require_safety_unlock": { "type": "boolean", "default": false, "description": "Force SafetyLocked on attach regardless of handshake." },
                    "hysteresis_override": hysteresis_hint_schema(false),
                    "max_rate_hz_override": { "type": "integer", "minimum": 1, "description": "Optional max control/perception cadence cap (Hz)." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_BODY_PATCH,
                "Partially update an existing Body Adapter entry while preserving omitted fields (pass null to clear nullable fields)",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Existing Body identifier."),
                    "display_name": nullable_string_prop("Replace or clear (null) display_name."),
                    "transport": transport_schema(),
                    "enabled": { "type": "boolean", "description": "Hot-enable or disable this Body." },
                    "secret_env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Write-only stdio secret env entries to upsert in EmbodiedVault while preserving untouched keys." },
                    "unset_secret_env": { "type": "array", "items": { "type": "string", "minLength": 1, "description": "Secret env key name to delete from EmbodiedVault." }, "description": "Specific stdio secret env keys to delete from EmbodiedVault." },
                    "clear_secret_env": { "type": "boolean", "default": false, "description": "Delete all stored stdio secret env entries for this Body from EmbodiedVault." },
                    "default_cerebellum_id": nullable_string_prop("Replace or clear (null) default Cerebellum binding."),
                    "cerebellum_disabled": { "type": "boolean", "description": "Update Brain-only mode flag." },
                    "force_require_safety_unlock": { "type": "boolean", "description": "Update safety-unlock enforcement override." },
                    "hysteresis_override": hysteresis_hint_schema(true),
                    "max_rate_hz_override": { "type": ["integer", "null"], "minimum": 1, "description": "Replace or clear (null) max_rate_hz_override." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_BODY_REMOVE,
                "Remove a Body, revoke its Reverse-WS token, delete its vault secrets, stop its session, and unmount its dynamic tools",
            )
            .with_input_schema(body_id_schema("Target Body identifier.")),
            ControlActionSpec::new(
                CONTROL_BODY_SET_ENABLED,
                "Hot-enable or disable a Body without deleting its config, Reverse-WS token, or vault secrets (strictly operator Control only)",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id", "enabled"],
                "properties": {
                    "body_id": id_prop("Target Body identifier."),
                    "enabled": { "type": "boolean", "description": "true to enable (start connector / accept connections), false to stop session, disconnect, and unmount tools immediately." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_BODY_BIND_CEREBELLUM,
                "Bind a Body to a registered remote Cerebellum (pass null or 'none' for Brain-only mode)",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Target Body identifier."),
                    "cerebellum_id": nullable_string_prop("Target Cerebellum ID, or null/'none' for Brain-only mode.")
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_BODY_TOKEN_CREATE,
                "Mint a fresh one-time Reverse-WS Bearer token for a Body (only salted SHA-256 hash is stored)",
            )
            .with_input_schema(body_id_schema("Target Body identifier.")),
            ControlActionSpec::new(
                CONTROL_BODY_TOKEN_REVOKE,
                "Revoke a Body's active Reverse-WS Bearer token and drop any live connection",
            )
            .with_input_schema(body_id_schema("Target Body identifier.")),
            ControlActionSpec::new(
                CONTROL_BODY_UNLOCK,
                "Explicitly unlock a Body's safety lock (SafetyLocked/EmergencyHold/PausedByHuman -> ReadyIdle); strictly operator Control only",
            )
            .with_input_schema(safety_lock_schema()),
            ControlActionSpec::new(
                CONTROL_BODY_LOCK,
                "Explicitly engage a Body's safety lock and send SafetyLock (callable by operator Control or authorized safety extensions)",
            )
            .with_input_schema(safety_lock_schema()),
            ControlActionSpec::new(
                CONTROL_BODY_SENSE,
                "Read-only: pull an atomic live perception snapshot from an online Body, optionally uploading OMBF visual frames into /v1/blobs for browser-native blob.presign streaming",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Target online Body identifier."),
                    "include_media": { "type": "boolean", "default": false, "description": "Capture fresh media frames and upload them into /v1/blobs returning BlobIds." },
                    "stream_ids": { "type": "array", "items": { "type": "string", "minLength": 1, "description": "Declared Body media stream identifier." }, "description": "Optional subset of Body media stream IDs to capture." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_SESSION_LIST,
                "List tracked Body sessions with optional online, state, and bound bot_id filters",
            )
            .with_input_schema(list_filter_schema()),
            ControlActionSpec::new(
                CONTROL_SESSION_INSPECT,
                "Inspect one Body session snapshot (lease owner, safety lock, active directive, telemetry counters)",
            )
            .with_input_schema(body_id_schema("Target Body identifier.")),
            ControlActionSpec::new(
                CONTROL_SESSION_TRACE,
                "Export bounded black-box Cerebellum ticks from SessionRecorder with optional after_step_sequence incremental cursor",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Target Body identifier."),
                    "limit": { "type": "integer", "minimum": 1, "maximum": 4096, "description": "Maximum trace entries to return (default 50)." },
                    "after_step_sequence": { "type": "integer", "minimum": 0, "description": "Exclusive lower bound returning only ticks with step_sequence > after_step_sequence." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_SESSION_DETACH,
                "Forcefully stop Cerebellum actuation and detach a Body session from its bound Bot (callable by operator Control or authorized safety extensions)",
            )
            .with_input_schema(json!({
                "type": "object",
                "required": ["body_id"],
                "properties": {
                    "body_id": id_prop("Target Body identifier."),
                    "reason": { "type": "string", "description": "Optional audit reason recorded in logs and signals." }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                CONTROL_SESSION_EMERGENCY_STOP,
                "Safety kill-switch: trigger EmergencyHold and PausedByHuman on one Body or all Bodies (callable by operator Control or authorized safety extensions)",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "body_id": id_prop("Optional target Body identifier (omit to emergency-stop all Bodies)."),
                    "reason": { "type": "string", "description": "Optional emergency stop reason recorded in logs, bot alert, and signal." }
                },
                "additionalProperties": false
            })),
        ]);
    spec.interface = proto::InterfaceContract::new(
        EMBODIED_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )
    .ok();
    spec
}

/// Builds the complete self-described custom [`SignalSpec`] catalog (7 signals, all tagged with
/// `SignalContract` `signal:embodied@1.0`) for `namespace`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn signal_specs(namespace: &str) -> Vec<SignalSpec> {
    let contract = proto::SignalContract::new(
        EMBODIED_CONTROL_NAMESPACE,
        proto::ContractVersion::new(1, 0),
    )
    .ok();
    let attach = |mut spec: SignalSpec| {
        spec.contract.clone_from(&contract);
        spec
    };
    vec![
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_BODY_ONLINE))
                .with_description(
                    "Emitted when an external Body Adapter authenticates and completes body.handshake",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["body_id", "display_name", "require_safety_unlock", "domain_tool_count", "connected_at_ms"],
                    "properties": {
                        "body_id": id_prop("Connected Body identifier."),
                        "display_name": { "type": "string" },
                        "kind_label": nullable_string_prop("Optional pure display category label."),
                        "require_safety_unlock": { "type": "boolean" },
                        "domain_tool_count": { "type": "integer", "minimum": 0 },
                        "media_stream_ids": { "type": "array", "items": { "type": "string" } },
                        "connected_at_ms": { "type": "integer" }
                    }
                })),
        ),
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_BODY_OFFLINE))
                .with_description("Emitted when a connected Body Adapter disconnects")
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["body_id", "reason", "grace_secs", "disconnected_at_ms"],
                    "properties": {
                        "body_id": id_prop("Disconnected Body identifier."),
                        "reason": { "type": "string" },
                        "grace_secs": { "type": "integer", "minimum": 0 },
                        "disconnected_at_ms": { "type": "integer" }
                    }
                })),
        ),
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_SESSION_CHANGED))
                .with_description(
                    "Emitted on every session lease, directive, stop, human takeover, or disconnect state transition",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["body_id", "change", "state", "safety_locked", "directive_revision", "changed_at_ms"],
                    "properties": {
                        "body_id": id_prop("Target Body identifier."),
                        "change": {
                            "type": "string",
                            "enum": ["attached", "detached", "directive_updated", "stopped", "human_takeover", "human_released", "disconnected"]
                        },
                        "state": { "type": "string", "enum": session_state_enum() },
                        "bound_bot_id": nullable_string_prop("Bound specialist BotId, if attached."),
                        "safety_locked": { "type": "boolean" },
                        "directive_revision": { "type": "integer", "minimum": 0 },
                        "directive_intent": nullable_string_prop("Active directive intent preview, if set."),
                        "active_cerebellum_id": nullable_string_prop("Active remote Cerebellum ID, if any."),
                        "hold_reason": nullable_string_prop("Optional hold or transition reason."),
                        "changed_at_ms": { "type": "integer" }
                    }
                })),
        ),
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_SESSION_ESCALATED))
                .with_description(
                    "Emitted when EscalationGate dispatches a non-urgent escalation to a bound specialist Bot",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["body_id", "code", "urgency", "halt_cerebellum", "reason", "directive_revision", "escalated_at_ms"],
                    "properties": {
                        "body_id": id_prop("Target Body identifier."),
                        "bound_bot_id": nullable_string_prop("Notified specialist BotId, if attached."),
                        "code": { "type": "string" },
                        "urgency": { "type": "string", "enum": ["normal", "high", "urgent"] },
                        "halt_cerebellum": { "type": "boolean" },
                        "reason": { "type": "string" },
                        "directive_revision": { "type": "integer", "minimum": 0 },
                        "escalated_at_ms": { "type": "integer" }
                    }
                })),
        ),
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_SESSION_EMERGENCY))
                .with_description(
                    "Emitted with one canonical schema whenever a Body hazard, urgent escalation, or operator kill-switch triggers EmergencyHold/PausedByHuman",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["body_id", "source", "code", "urgency", "halt_cerebellum", "reason", "directive_revision", "triggered_at_ms"],
                    "properties": {
                        "body_id": id_prop("Target Body identifier."),
                        "source": { "type": "string", "enum": ["operator", "body", "escalation"] },
                        "code": { "type": "string" },
                        "urgency": { "type": "string", "enum": ["normal", "high", "urgent"] },
                        "halt_cerebellum": { "type": "boolean" },
                        "reason": { "type": "string" },
                        "directive_revision": { "type": "integer", "minimum": 0 },
                        "triggered_at_ms": { "type": "integer" }
                    }
                })),
        ),
        attach(
            SignalSpec::new(signal_name(
                namespace,
                SIGNAL_SUFFIX_SESSION_SAFETY_LOCK_CHANGED,
            ))
            .with_description(
                "Emitted when a Body's explicit safety lock transitions between locked and unlocked",
            )
            .with_payload_schema(json!({
                "type": "object",
                "required": ["body_id", "locked", "state", "reason", "changed_at_ms"],
                "properties": {
                    "body_id": id_prop("Target Body identifier."),
                    "locked": { "type": "boolean" },
                    "state": { "type": "string", "enum": session_state_enum() },
                    "reason": { "type": "string" },
                    "changed_at_ms": { "type": "integer" }
                }
            })),
        ),
        attach(
            SignalSpec::new(signal_name(namespace, SIGNAL_SUFFIX_REGISTRY_CHANGED))
                .with_description(
                    "Emitted whenever a Cerebellum or Body registry record is created, patched, removed, bound, or has its token rotated/revoked",
                )
                .with_payload_schema(json!({
                    "type": "object",
                    "required": ["entity", "id", "action", "changed_at_ms"],
                    "properties": {
                        "entity": { "type": "string", "enum": ["cerebellum", "body"] },
                        "id": id_prop("Mutated Cerebellum or Body identifier."),
                        "action": { "type": "string", "enum": ["upserted", "patched", "removed", "enabled", "disabled", "bound", "token_created", "token_revoked"] },
                        "changed_at_ms": { "type": "integer" }
                    }
                })),
        ),
    ]
}
