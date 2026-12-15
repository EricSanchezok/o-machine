// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative built-in kernel Control Plane catalog exposed by `"control.list"` so clients and
//! SDKs can introspect every core operation and JSON `input_schema` without hardcoding.

use proto::control::{ControlActionSpec, ControlServiceSummary};
use proto::{ContractVersion, InterfaceContract};
use serde_json::json;

/// Returns every built-in kernel Control Plane namespace (excluding `"ext"`, which is provided by
/// `ext::ext_control_service_summary`, and host-mounted services like `"oracle"` / `"host"`).
#[must_use]
pub(crate) fn builtin_kernel_control_services() -> Vec<ControlServiceSummary> {
    let mut services = Vec::with_capacity(22);
    services.extend(runtime_services());
    services.extend([
        blob_service(),
        slot_service(),
        state_service(),
        secret_service(),
        timeline_service(),
        event_service(),
        inference_service(),
        bot_service(),
        skill_service(),
        signal_service(),
        token_service(),
        identity_service(),
        pair_service(),
    ]);
    services
}

fn kernel_service(
    namespace: &str,
    description: &str,
    actions: Vec<ControlActionSpec>,
) -> ControlServiceSummary {
    ControlServiceSummary {
        namespace: namespace.to_owned(),
        interface: InterfaceContract::new("kernel", ContractVersion::new(1, 0)).ok(),
        owner: None,
        description: Some(description.to_owned()),
        actions,
    }
}

fn empty_schema() -> proto::Value {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

fn time_window_schema(extra_prop: Option<(&str, &str)>) -> proto::Value {
    let mut props = serde_json::Map::new();
    props.insert("start_ms".to_owned(), json!({ "type": "integer" }));
    props.insert("end_ms".to_owned(), json!({ "type": "integer" }));
    props.insert(
        "limit".to_owned(),
        json!({ "type": "integer", "minimum": 1 }),
    );
    if let Some((name, desc)) = extra_prop {
        props.insert(
            name.to_owned(),
            json!({ "type": "string", "description": desc }),
        );
    }
    json!({
        "type": "object",
        "properties": props,
        "additionalProperties": false
    })
}

fn runtime_services() -> Vec<ControlServiceSummary> {
    vec![
        kernel_service(
            "status",
            "Top-level runtime status snapshot (invoke bare op 'status')",
            Vec::new(),
        ),
        kernel_service(
            "config",
            "Inspect and hot-patch runtime configuration overrides",
            vec![
                ControlActionSpec::new("get", "Read active hot-reloadable runtime configuration")
                    .with_input_schema(empty_schema()),
                ControlActionSpec::new(
                    "patch",
                    "Validate, persist, and hot-apply partial runtime configuration patch",
                )
                .with_input_schema(json!({ "type": "object" })),
            ],
        ),
        kernel_service(
            "model",
            "List registered Oracle models and failover route aliases",
            vec![
                ControlActionSpec::new("list", "List available Oracle models and route aliases")
                    .with_input_schema(empty_schema()),
            ],
        ),
        capability_service(),
        kernel_service(
            "control",
            "Self-describing reflection over kernel, host, and extension Control Plane services",
            vec![
                ControlActionSpec::new(
                    "list",
                    "List Control Plane services, declared actions, and input schemas",
                )
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "scope": { "type": "string", "enum": ["all", "kernel", "extensions"] },
                        "namespace": { "type": "string" }
                    },
                    "additionalProperties": false
                })),
            ],
        ),
        kernel_service(
            "hook",
            "Inspect registered synchronous boundary hooks",
            vec![
                ControlActionSpec::new("list", "List mounted boundary hooks in execution order")
                    .with_input_schema(empty_schema()),
            ],
        ),
        kernel_service(
            "metrics",
            "Query persisted runtime metrics time series",
            vec![
                ControlActionSpec::new("series", "Query metrics samples over a time window")
                    .with_input_schema(time_window_schema(None)),
            ],
        ),
        kernel_service(
            "usage",
            "Query LLM token and cost usage records and summaries",
            vec![
                ControlActionSpec::new("list", "List itemized inference usage records")
                    .with_input_schema(time_window_schema(Some((
                        "caller_prefix",
                        "Filter records by caller prefix",
                    )))),
                ControlActionSpec::new("summary", "Aggregate token and cost usage summary")
                    .with_input_schema(time_window_schema(Some((
                        "caller_prefix",
                        "Filter summary by caller prefix",
                    )))),
            ],
        ),
        kernel_service(
            "trace",
            "Query structured runtime diagnostic trace entries",
            vec![
                ControlActionSpec::new("list", "List structured traces over a time window")
                    .with_input_schema(time_window_schema(Some((
                        "kind_prefix",
                        "Filter traces by kind prefix",
                    )))),
            ],
        ),
    ]
}

fn capability_service() -> ControlServiceSummary {
    kernel_service(
        "capability",
        "Inspect mounted capabilities, groups, and delegatable Bot claims, or invoke Bot-mounted capabilities",
        vec![
            ControlActionSpec::new("list", "List online capabilities, groups, and Bot claims")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new(
                "bot_list",
                "List capabilities callable by a specific Bot via the workspace CLI bridge",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": { "bot_id": { "type": "string" } },
                "required": ["bot_id"],
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "bot_invoke",
                "Invoke one capability mounted on a specific Bot without appending to Timeline::Bot",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "capability": { "type": "string" },
                    "args": { "type": "object" }
                },
                "required": ["bot_id", "capability", "args"],
                "additionalProperties": false
            })),
        ],
    )
}

fn blob_service() -> ControlServiceSummary {
    kernel_service(
        "blob",
        "Inspect, presign short-lived downloads for, and garbage-collect content-addressed blobs",
        vec![
            ControlActionSpec::new("head", "Inspect blob metadata and byte length")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new(
                "presign",
                "Mint short-lived Ed25519-signed ?ticket= download URL for a blob",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "ttl_secs": { "type": "integer", "minimum": 1, "maximum": 300 },
                    "disposition": { "type": "string", "enum": ["inline", "attachment"] }
                },
                "required": ["id"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("sweep", "Garbage-collect expired unpinned ephemeral blobs")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "ttl_ms": { "type": "integer", "minimum": 0 } },
                    "additionalProperties": false
                })),
        ],
    )
}

fn slot_service() -> ControlServiceSummary {
    kernel_service(
        "slot",
        "Manage static system-prompt slots (Zone 0C / Zone B0D)",
        vec![
            ControlActionSpec::new("list", "List static prompt slots visible to the caller")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new("put", "Upsert a static prompt slot").with_input_schema(json!({
                "type": "object",
                "properties": {
                    "slot_id": { "type": "string" },
                    "content": { "type": "string" },
                    "exposure": { "type": "string", "enum": ["foreground", "bot", "both"] }
                },
                "required": ["slot_id", "content"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("delete", "Delete a static prompt slot by slot_id")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "slot_id": { "type": "string" } },
                    "required": ["slot_id"],
                    "additionalProperties": false
                })),
        ],
    )
}

fn state_service() -> ControlServiceSummary {
    kernel_service(
        "state",
        "Read, write, CAS, delete, and keyset-scan JSON StateStore entries",
        vec![
            ControlActionSpec::new("get", "Read one JSON value by key").with_input_schema(json!({
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("set", "Write one JSON value by key").with_input_schema(json!({
                "type": "object",
                "properties": { "key": { "type": "string" }, "value": {} },
                "required": ["key", "value"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("cas", "Atomically compare-and-set one JSON key")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "key": { "type": "string" }, "expected": {}, "next": {} },
                    "required": ["key", "next"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("delete", "Delete one state key").with_input_schema(json!({
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("scan", "Keyset-paginated prefix scan over StateStore")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "prefix": { "type": "string" },
                        "after_key": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
                    },
                    "additionalProperties": false
                })),
        ],
    )
}

fn secret_service() -> ControlServiceSummary {
    kernel_service(
        "secret",
        "Isolated host SecretStore credential vault Syscall surface",
        vec![
            ControlActionSpec::new("get", "Read a secret value by namespace and key")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "namespace": { "type": "string" }, "key": { "type": "string" } },
                    "required": ["key"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("set", "Store or replace a secret value").with_input_schema(
                json!({
                    "type": "object",
                    "properties": {
                        "namespace": { "type": "string" },
                        "key": { "type": "string" },
                        "value": { "type": "string" }
                    },
                    "required": ["key", "value"],
                    "additionalProperties": false
                }),
            ),
            ControlActionSpec::new("cas", "Atomically compare-and-set a secret value")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "namespace": { "type": "string" },
                        "key": { "type": "string" },
                        "expected": { "type": ["string", "null"] },
                        "value": { "type": ["string", "null"] }
                    },
                    "required": ["key", "expected"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("delete", "Delete a secret by key").with_input_schema(json!({
                "type": "object",
                "properties": { "namespace": { "type": "string" }, "key": { "type": "string" } },
                "required": ["key"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("list_keys", "List secret key names without exposing values")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "namespace": { "type": "string" } },
                    "additionalProperties": false
                })),
        ],
    )
}

fn timeline_service() -> ControlServiceSummary {
    kernel_service(
        "timeline",
        "Submit/cancel inputs and inspect or compact Foreground, Bot, and Channel timelines",
        vec![
            ControlActionSpec::new("submit", "Submit multimodal trigger input to Foreground")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "parts": { "type": "array" },
                        "priority": { "type": "string", "enum": ["urgent", "high", "normal", "low"] },
                        "source_id": { "type": "string" },
                        "source_kind": { "type": "string" },
                        "meta": { "type": "object" },
                        "reply_to": { "type": "integer", "minimum": 1 },
                        "idempotency_key": { "type": "string" }
                    },
                    "required": ["parts"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new(
                "cancel",
                "Purge queued source inputs and abort active turn(s), optionally targeting one turn_id",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "source_id": { "type": "string" },
                    "turn_id": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "context",
                "Inspect read-only context token occupancy and compaction state",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "timeline": { "type": "string" },
                    "include_summary": { "type": "boolean" }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "compact",
                "Run Turn-boundary manual compaction on Foreground or an idle Bot",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "timeline": { "type": "string" },
                    "keep_recent": { "type": "integer", "minimum": 1 },
                    "instructions": { "type": "string" }
                },
                "required": ["timeline"],
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "surface",
                "Inspect an actor's assembled static TurnSurface (tools, skills, hooks, slots)",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "timeline": { "type": "string" },
                    "include_prompt": { "type": "boolean" }
                },
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "channels",
                "List merged persisted and online external Channel ledgers",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": 500 } },
                "additionalProperties": false
            })),
        ],
    )
}

fn event_service() -> ControlServiceSummary {
    kernel_service(
        "event",
        "List, fetch, search, and passively append immutable EventStore tape records",
        vec![
            ControlActionSpec::new("list", "Paginate events on foreground, bot, or channel")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "timeline": { "type": "string" },
                        "since_id": { "type": "integer", "minimum": 0 },
                        "before_id": { "type": "integer", "minimum": 1 },
                        "limit": { "type": "integer", "minimum": 1 }
                    },
                    "additionalProperties": false
                })),
            ControlActionSpec::new("get", "Fetch one event by ID with optional context window")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "timeline": { "type": "string" },
                        "event_id": { "type": "integer", "minimum": 1 },
                        "around": { "type": "integer", "minimum": 0, "maximum": 50 }
                    },
                    "required": ["timeline", "event_id"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("search", "Search timeline events by text, kind, and time")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "timeline": { "type": "string" },
                        "query": { "type": "string" },
                        "kinds": { "type": "array", "items": { "type": "string", "enum": ["user", "assistant", "capability_result"] } },
                        "since_ms": { "type": "integer" },
                        "until_ms": { "type": "integer" },
                        "before_id": { "type": "integer", "minimum": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                    },
                    "required": ["timeline"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new(
                "append",
                "Passively record an immutable event onto channel or foreground without waking inference",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "timeline": { "type": "string" },
                    "role": { "type": "string", "enum": ["user", "assistant"] },
                    "parts": { "type": "array" },
                    "source_id": { "type": "string" },
                    "source_kind": { "type": "string" },
                    "meta": { "type": "object" },
                    "interrupted": { "type": "boolean" },
                    "reply_to": { "type": "integer", "minimum": 1 },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["timeline", "role", "parts"],
                "additionalProperties": false
            })),
        ],
    )
}

fn inference_service() -> ControlServiceSummary {
    kernel_service(
        "inference",
        "Metered single-shot non-tool LLM generation Syscall",
        vec![
            ControlActionSpec::new("generate", "Run one metered non-tool LLM generation")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "slot": {
                            "type": "string",
                            "enum": ["default", "bot", "utility", "arbiter"],
                            "description": "Logical kernel compute slot inheriting its configured model and reasoning effort (mutually exclusive with 'model' and 'reasoning_effort')"
                        },
                        "model": {
                            "type": "string",
                            "description": "Explicit Oracle model ID or route alias (mutually exclusive with 'slot')"
                        },
                        "system": {
                            "description": "Optional system instructions as a string or Part array"
                        },
                        "prompt": {
                            "type": "string",
                            "description": "Single-text user prompt shorthand (alternative to 'parts')"
                        },
                        "parts": {
                            "type": "array",
                            "description": "Structured multimodal user prompt Part array (alternative to 'prompt')"
                        },
                        "temperature": {
                            "type": "number",
                            "description": "Optional sampling temperature"
                        },
                        "max_tokens": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Optional completion token cap"
                        },
                        "reasoning_effort": {
                            "type": "string",
                            "enum": ["off", "low", "medium", "high", "max"],
                            "description": "Optional reasoning effort level when targeting an explicit 'model' (forbidden when using 'slot')"
                        },
                        "extra": {
                            "type": "object",
                            "description": "Optional provider-specific extra request parameters"
                        }
                    },
                    "additionalProperties": false
                })),
        ],
    )
}

fn bot_service() -> ControlServiceSummary {
    kernel_service(
        "bot",
        "Spawn, inspect, query, patch, message, stop, and close persistent specialist Bots",
        vec![
            ControlActionSpec::new("roster", "Return the live top-N non-closed Bot roster")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new("get", "Fetch full BotRecord by bot_id").with_input_schema(
                json!({
                    "type": "object",
                    "properties": { "bot_id": { "type": "string" } },
                    "required": ["bot_id"],
                    "additionalProperties": false
                }),
            ),
            ControlActionSpec::new("query", "Filter, search, and paginate Bots").with_input_schema(
                json!({
                    "type": "object",
                    "properties": {
                        "status": { "type": "string" },
                        "in_roster": { "type": "boolean" },
                        "owner": { "type": "string" },
                        "labels": { "type": "object" },
                        "keyword": { "type": "string" },
                        "cursor": { "type": "object" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                    }
                }),
            ),
            ControlActionSpec::new("spawn", "Create a specialist Bot and optionally wake it")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "role": { "type": "string" },
                        "instructions": { "type": "string" },
                        "parts": { "type": "array" },
                        "policy": { "type": "object" },
                        "model": { "type": "string" },
                        "reasoning_effort": { "type": "string" },
                        "labels": { "type": "object" }
                    },
                    "required": ["name", "role"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("patch", "Partially update a non-closed Bot's configuration")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string" },
                        "name": { "type": "string" },
                        "role": { "type": "string" },
                        "instructions": {},
                        "policy": { "type": "object" },
                        "model": {},
                        "reasoning_effort": {},
                        "labels": { "type": "object" }
                    },
                    "required": ["bot_id"]
                })),
            ControlActionSpec::new("talk", "Deliver a multimodal message to a Bot")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "bot_id": { "type": "string" },
                        "parts": { "type": "array" },
                        "priority": { "type": "string", "enum": ["urgent", "high", "normal", "low"] },
                        "idempotency_key": { "type": "string" }
                    },
                    "required": ["bot_id", "parts"],
                    "additionalProperties": false
                })),
            ControlActionSpec::new("stop", "Abort an active Bot turn").with_input_schema(json!({
                "type": "object",
                "properties": { "bot_id": { "type": "string" } },
                "required": ["bot_id"],
                "additionalProperties": false
            })),
            ControlActionSpec::new("close", "Soft-archive a Bot as Closed").with_input_schema(
                json!({
                    "type": "object",
                    "properties": { "bot_id": { "type": "string" } },
                    "required": ["bot_id"],
                    "additionalProperties": false
                }),
            ),
        ],
    )
}

fn skill_service() -> ControlServiceSummary {
    kernel_service(
        "skill",
        "Manage cloud-authoritative Agent Skills packages",
        vec![
            ControlActionSpec::new("list", "List registered skills with ETag support")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "if_none_match": { "type": "string" } },
                    "additionalProperties": false
                })),
            ControlActionSpec::new("get", "Inspect one skill record and files").with_input_schema(
                json!({
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
            ControlActionSpec::new("put", "Upsert a durable cloud skill bundle").with_input_schema(
                json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "description": { "type": "string" },
                        "files": { "type": "array" }
                    },
                    "required": ["name", "files"]
                }),
            ),
            ControlActionSpec::new("delete", "Delete a cloud skill by name").with_input_schema(
                json!({
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
        ],
    )
}

fn signal_service() -> ControlServiceSummary {
    kernel_service(
        "signal",
        "Inspect declared custom signals and emit custom SignalBus events",
        vec![
            ControlActionSpec::new("list", "List declared custom signal schemas")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new("emit", "Emit a custom extension or operator signal")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "payload": {},
                        "parent_signal_id": { "type": "string" }
                    },
                    "required": ["name", "payload"],
                    "additionalProperties": false
                })),
        ],
    )
}

fn token_service() -> ControlServiceSummary {
    kernel_service(
        "token",
        "Self-introspect, mint, rotate, list, put, and revoke bearer tokens",
        vec![
            ControlActionSpec::new(
                "whoami",
                "Inspect calling token's redacted identity, planes, permissions, and machine_id",
            )
            .with_input_schema(empty_schema()),
            ControlActionSpec::new("list", "List active non-expired bearer token summaries")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new("create", "Mint a new scoped persisted bearer token")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "source_id": { "type": "string" },
                        "planes": { "type": "object" },
                        "label": { "type": "string" },
                        "extension": { "type": "object" },
                        "ttl_secs": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["source_id", "planes"]
                })),
            ControlActionSpec::new("rotate", "Atomically rotate a persisted bearer token")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "ttl_secs": { "type": "integer", "minimum": 1 },
                        "grace_secs": { "type": "integer", "minimum": 0 }
                    },
                    "additionalProperties": false
                })),
            ControlActionSpec::new("put", "Persist a bearer token by raw secret or SHA-256 hex")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "policy": { "type": "object" },
                        "token": { "type": "string" },
                        "sha256_hex": { "type": "string" }
                    },
                    "required": ["id", "policy"]
                })),
            ControlActionSpec::new("revoke", "Immediately revoke a persisted bearer token")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" } },
                    "required": ["id"],
                    "additionalProperties": false
                })),
        ],
    )
}

fn identity_service() -> ControlServiceSummary {
    kernel_service(
        "identity",
        "Inspect KERI machine identity, sign payloads, and update signed profile metadata",
        vec![
            ControlActionSpec::new(
                "get",
                "Fetch verifiable IdentityLog and SignedIdentityProfile",
            )
            .with_input_schema(empty_schema()),
            ControlActionSpec::new(
                "sign",
                "Produce a domain-separated Ed25519 signature bound to caller source_id",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "purpose": { "type": "string" },
                    "payload_b64": { "type": "string" }
                },
                "required": ["purpose", "payload_b64"],
                "additionalProperties": false
            })),
            ControlActionSpec::new(
                "update_profile",
                "Patch and re-sign machine display_name, handle, or endpoints",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "display_name": {},
                    "handle": {},
                    "endpoints": { "type": "array", "items": { "type": "string" } }
                }
            })),
        ],
    )
}

fn pair_service() -> ControlServiceSummary {
    kernel_service(
        "pair",
        "Mint, list, and revoke single-use device/extension pairing tickets",
        vec![
            ControlActionSpec::new(
                "create",
                "Mint a single-use pairing ticket and om://pair URI",
            )
            .with_input_schema(json!({
                "type": "object",
                "properties": {
                    "source_id": { "type": "string" },
                    "planes": { "type": "object" },
                    "label": { "type": "string" },
                    "extension": { "type": "object" },
                    "ttl_secs": { "type": "integer", "minimum": 1 },
                    "endpoints": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["source_id", "planes"]
            })),
            ControlActionSpec::new("list", "List active pending pairing tickets")
                .with_input_schema(empty_schema()),
            ControlActionSpec::new("revoke", "Revoke a pending pairing ticket by ticket_id")
                .with_input_schema(json!({
                    "type": "object",
                    "properties": { "ticket_id": { "type": "string" } },
                    "required": ["ticket_id"],
                    "additionalProperties": false
                })),
        ],
    )
}
