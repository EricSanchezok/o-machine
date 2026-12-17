// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end tests for the unified semantic capability error architecture:
//! - Malformed JSON arguments (`args_parse_error`) short-circuiting before hooks/execution
//! - Visibility-safe fuzzy `"Did you mean ...?"` capability suggestions (omitted prefix + typos)
//! - Exposure (`Foreground` vs `Bot`) and `BotPolicy` actionable delegation/escalation hints
//! - Precompiled JSON Schema validation (required, unknown + typo, type, `null`-on-optional,
//!   enum, numeric/array bounds, nested objects, generic `oneOf` summaries, error cap)
//! - Graceful degradation for invalid third-party schemas
//! - Distinct `BeforeCapability` `Deny` (`[denied]`) vs `FailClosed` crash (`[hook_failed]`)
//! - Timeout, extension disconnect (without leaking wire `cap_*` IDs), and lossless multimodal
//!   remote `CapabilityOutput::error(parts)` pass-through
//! - Compilation check for all built-in capability schemas.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use kernel::KernelError;
use kernel::bot::BotSender;
use kernel::capability::{Capability, CapabilityGroupMeta, CapabilityOutput, InvokeContext};
use kernel::gateway::TokenPolicy;
use kernel::hook::{Hook, HookContext};
use kernel::store::{BlobStore, EventStore, Timeline};
use proto::Value;
use proto::capability::{
    AgentExposure, CapabilityCall, CapabilityGroup, CapabilitySpec, InterruptPolicy,
};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Source};
use proto::hook::{
    AfterCapabilityOutput, BeforeCapabilityVerdict, HookFailurePolicy, HookInput, HookMeta,
    HookOutput, HookPoint,
};
use proto::policy::{BotPolicy, BotPolicyLayer, CapabilitySelector, PolicyRule};
use proto::wire::{ExtensionClientFrame, ExtensionRegistration, ExtensionServerFrame};
use serde_json::json;

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

struct CountingCapability {
    spec: CapabilitySpec,
    invocations: Arc<AtomicUsize>,
}

#[async_trait]
impl Capability for CountingCapability {
    fn spec(&self) -> &CapabilitySpec {
        &self.spec
    }

    async fn invoke(&self, _args: Value, _ctx: InvokeContext) -> kernel::Result<CapabilityOutput> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        Ok(CapabilityOutput::text("executed"))
    }
}

struct CountingBeforeHook {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Hook for CountingBeforeHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::BeforeCapability(_) = input else {
            return Err(KernelError::InvalidArgument("wrong hook point".to_owned()));
        };
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow))
    }
}

struct DenyOrCrashBeforeHook;

#[async_trait]
impl Hook for DenyOrCrashBeforeHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::BeforeCapability(payload) = input else {
            return Err(KernelError::InvalidArgument("wrong hook point".to_owned()));
        };
        match payload.args.get("mode").and_then(Value::as_str) {
            Some("deny") => Ok(HookOutput::BeforeCapability(
                BeforeCapabilityVerdict::Deny {
                    reason: "blocked by security rule".to_owned(),
                },
            )),
            Some("crash") => Err(KernelError::store(
                kernel::StoreErrorKind::Unavailable,
                "policy backend crashed",
            )),
            _ => Ok(HookOutput::BeforeCapability(BeforeCapabilityVerdict::Allow)),
        }
    }
}

struct RecordingAfterHook {
    seen_part_counts: Arc<std::sync::Mutex<Vec<(String, usize, bool)>>>,
}

#[async_trait]
impl Hook for RecordingAfterHook {
    async fn call(&self, input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        let HookInput::AfterCapability(payload) = input else {
            return Err(KernelError::InvalidArgument("wrong hook point".to_owned()));
        };
        if let Ok(mut guard) = self.seen_part_counts.lock() {
            guard.push((payload.name, payload.parts.len(), payload.is_error));
        }
        Ok(HookOutput::AfterCapability(AfterCapabilityOutput::Keep))
    }
}

fn find_cap_result(items: &[EventKind], target_call_id: &str) -> Option<(bool, Vec<Part>, String)> {
    items.iter().find_map(|item| match item {
        EventKind::CapabilityResult {
            call_id,
            parts,
            is_error,
        } if call_id == target_call_id => {
            Some((*is_error, parts.clone(), concat_parts_text(parts)))
        }
        _ => None,
    })
}

fn open_spec(name: &str) -> CapabilitySpec {
    CapabilitySpec {
        name: name.to_owned(),
        description: format!("test tool {name}"),
        params_schema: json!({
            "type": "object",
            "properties": {
                "x": { "type": "string" }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn args_parse_error_short_circuits_before_hooks_even_for_all_optional_tools() -> TestResult {
    let h = TestHarness::new();
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let cap_calls = Arc::new(AtomicUsize::new(0));

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "opt".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(CountingCapability {
            spec: open_spec("ping"),
            invocations: Arc::clone(&cap_calls),
        })],
    )?;
    h.kernel.hooks().register(
        "audit",
        HookMeta::new("before_cap", HookPoint::BeforeCapability),
        Arc::new(CountingBeforeHook {
            calls: Arc::clone(&hook_calls),
        }),
    )?;

    let (session, _rx) = h.connect_channel("cli:parse", "cli", "tok-parse")?;
    send_text_frame(&h, &session, "p1", "call opt__ping with bad json").await?;

    let mut bad_call = CapabilityCall::new("c_parse", "opt__ping", json!({}));
    bad_call.args_parse_error =
        Some("invalid JSON syntax: EOF while parsing an object (raw: {\"x\": \"abc)".to_owned());

    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![bad_call],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("recovered")));
    h.kernel.step().await?;

    assert_eq!(hook_calls.load(Ordering::SeqCst), 0);
    assert_eq!(cap_calls.load(Ordering::SeqCst), 0);

    let last_req = h
        .oracle
        .recorded_requests()
        .pop()
        .ok_or("missing follow-up request")?;
    let (is_error, _, text) =
        find_cap_result(&last_req.items, "c_parse").ok_or("missing c_parse result")?;
    assert!(is_error);
    assert!(text.starts_with("[invalid_json_arguments]"), "got: {text}");
    assert!(text.contains("invalid JSON syntax"), "got: {text}");
    assert!(text.contains("valid JSON object"), "got: {text}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn not_found_fuzzy_suggestions_respect_prefix_priority_and_caller_visibility() -> TestResult {
    let h = TestHarness::new();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ops".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(StaticCapability {
                spec: open_spec("deploy"),
                output: "deployed".to_owned(),
            }),
            Arc::new(StaticCapability {
                spec: open_spec("rollback"),
                output: "rolled-back".to_owned(),
            }),
        ],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ws".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Workspace shell".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(StaticCapability {
                spec: open_spec("exec"),
                output: "exec-ok".to_owned(),
            }),
            Arc::new(StaticCapability {
                spec: open_spec("proc"),
                output: "proc-ok".to_owned(),
            }),
        ],
    )?;

    let (session, _rx) = h.connect_channel("cli:nf", "cli", "tok-nf")?;
    send_text_frame(&h, &session, "nf-1", "test unknown tools").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c_prefix", "deploy", json!({})),
                CapabilityCall::new("c_typo", "ops__deplpy", json!({})),
                CapabilityCall::new("c_bot_only_short", "exec", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let fg_req = h.oracle.recorded_requests().pop().ok_or("missing fg req")?;

    let (e1, _, t1) = find_cap_result(&fg_req.items, "c_prefix").ok_or("missing c_prefix")?;
    assert!(e1);
    assert!(
        t1.starts_with("[capability_not_found]") && t1.contains("Did you mean: ops__deploy?"),
        "omitted prefix should suggest ops__deploy, got: {t1}"
    );

    let (e2, _, t2) = find_cap_result(&fg_req.items, "c_typo").ok_or("missing c_typo")?;
    assert!(e2);
    assert!(
        t2.starts_with("[capability_not_found]") && t2.contains("Did you mean: ops__deploy?"),
        "typo should suggest ops__deploy, got: {t2}"
    );

    // Foreground MUST NOT see Bot-only `ws__exec` leaked in suggestions or available list!
    let (e3, _, t3) =
        find_cap_result(&fg_req.items, "c_bot_only_short").ok_or("missing c_bot_only_short")?;
    assert!(e3);
    assert!(t3.starts_with("[capability_not_found]"), "got: {t3}");
    assert!(
        !t3.contains("ws__exec") && !t3.contains("ws__proc"),
        "Bot-only capabilities must NEVER leak to Foreground: {t3}"
    );

    // Spawn a Bot whose policy allows ONLY `ws__exec` (denying `ws__proc`):
    let mut layers = BTreeMap::new();
    layers.insert(
        "mount".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::AllowOnly {
                allow: vec![CapabilitySelector::Tool("ws__exec".to_owned())],
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    let policy = BotPolicy {
        layers,
        ..BotPolicy::default()
    };

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("b_prefix", "exec", json!({})),
                CapabilityCall::new("b_denied_short", "proc", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot done")));

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("scoped-bot", "Test policy visibility")
                .with_parts(vec![Part::text("try tools")])
                .with_policy(policy),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_events = h
        .events
        .list_since(Timeline::Bot(bot.id.as_str()), 0, 20)
        .await?;
    let bot_kinds: Vec<EventKind> = bot_events.into_iter().map(|e| e.kind).collect();

    let (be1, _, bt1) = find_cap_result(&bot_kinds, "b_prefix").ok_or("missing b_prefix")?;
    assert!(be1);
    assert!(
        bt1.contains("Did you mean: ws__exec?"),
        "Bot should get suggestion for allowed ws__exec, got: {bt1}"
    );

    let (be2, _, bt2) =
        find_cap_result(&bot_kinds, "b_denied_short").ok_or("missing b_denied_short")?;
    assert!(be2);
    assert!(
        !bt2.contains("ws__proc"),
        "Policy-denied tool ws__proc must NEVER leak in Bot suggestions: {bt2}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn exposure_and_policy_denials_provide_actionable_remediation_hints() -> TestResult {
    let h = TestHarness::new();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ws".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Workspace".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            Arc::new(StaticCapability {
                spec: open_spec("exec"),
                output: "ok".to_owned(),
            }),
            Arc::new(StaticCapability {
                spec: open_spec("proc"),
                output: "ok".to_owned(),
            }),
        ],
    )?;

    // 1. Foreground calls Bot-only `ws__exec` directly.
    let (session, _rx) = h.connect_channel("cli:exp", "cli", "tok-exp")?;
    send_text_frame(&h, &session, "e1", "try bot tool").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("fg_bot_tool", "ws__exec", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("understood")));
    h.kernel.step().await?;

    let fg_req = h.oracle.recorded_requests().pop().ok_or("missing fg req")?;
    let (is_err, _, text) =
        find_cap_result(&fg_req.items, "fg_bot_tool").ok_or("missing fg_bot_tool")?;
    assert!(is_err);
    assert!(text.starts_with("[unauthorized]"), "got: {text}");
    assert!(
        text.contains("group 'ws'") && text.contains("spawn") && text.contains("talk"),
        "expected delegation guidance, got: {text}"
    );

    // 2. Bot calls Foreground-only `send` AND policy-denied `ws__proc`.
    let mut layers = BTreeMap::new();
    layers.insert(
        "mount".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::AllowOnly {
                allow: vec![CapabilitySelector::Tool("ws__exec".to_owned())],
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    let policy = BotPolicy {
        layers,
        ..BotPolicy::default()
    };
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "bot_send",
                    "send",
                    json!({ "target": "cli:exp", "text": "hi" }),
                ),
                CapabilityCall::new("bot_denied", "ws__proc", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("escalating")));

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("policy-bot", "Check hints")
                .with_parts(vec![Part::text("go")])
                .with_policy(policy),
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_kinds: Vec<EventKind> = h
        .events
        .list_since(Timeline::Bot(bot.id.as_str()), 0, 20)
        .await?
        .into_iter()
        .map(|e| e.kind)
        .collect();

    let (e_send, _, t_send) = find_cap_result(&bot_kinds, "bot_send").ok_or("missing bot_send")?;
    assert!(e_send);
    assert!(
        t_send.starts_with("[unauthorized]")
            && t_send.contains("restricted to Foreground")
            && t_send.contains("talk"),
        "expected Foreground escalation hint, got: {t_send}"
    );

    let (e_pol, _, t_pol) =
        find_cap_result(&bot_kinds, "bot_denied").ok_or("missing bot_denied")?;
    assert!(e_pol);
    assert!(
        t_pol.starts_with("[unauthorized]")
            && t_pol.contains("not permitted by this bot's policy")
            && t_pol.contains("Do not retry"),
        "expected BotPolicy non-retry guidance, got: {t_pol}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn schema_validation_reports_rich_diagnostics_before_hooks_and_automatically_for_new_tools()
-> TestResult {
    let h = TestHarness::new();
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let tool_calls = Arc::new(AtomicUsize::new(0));

    // A brand-new capability that writes ZERO manual validation code inside `invoke`:
    let new_tool_spec = CapabilitySpec {
        name: "run_job".to_owned(),
        description: "Run a custom job".to_owned(),
        params_schema: json!({
            "type": "object",
            "required": ["cmd", "mode"],
            "properties": {
                "cmd": { "type": "string" },
                "cwd": { "type": "string" },
                "mode": { "type": "string", "enum": ["fast", "thorough"] },
                "retries": { "type": "integer", "minimum": 0, "maximum": 5 },
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "string" }
                },
                "options": {
                    "type": "object",
                    "properties": {
                        "dry_run": { "type": "boolean" },
                        "timeout_secs": { "type": "integer", "minimum": 1 }
                    },
                    "additionalProperties": false
                },
                "payload": {
                    "oneOf": [
                        {
                            "type": "object",
                            "required": ["type", "text"],
                            "properties": {
                                "type": { "const": "text" },
                                "text": { "type": "string" }
                            },
                            "additionalProperties": false
                        },
                        {
                            "type": "object",
                            "required": ["type", "id"],
                            "properties": {
                                "type": { "const": "blob" },
                                "id": { "type": "string" }
                            },
                            "additionalProperties": false
                        }
                    ]
                }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: vec!["job:{cmd}".to_owned()],
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    };

    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "custom".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(CountingCapability {
            spec: new_tool_spec,
            invocations: Arc::clone(&tool_calls),
        })],
    )?;
    h.kernel.hooks().register(
        "guard",
        HookMeta::new("count", HookPoint::BeforeCapability),
        Arc::new(CountingBeforeHook {
            calls: Arc::clone(&hook_calls),
        }),
    )?;

    let (session, _rx) = h.connect_channel("cli:val", "cli", "tok-val")?;
    send_text_frame(&h, &session, "v1", "test schema validation").await?;

    // Batch 1: all calls invalid -> hook_calls & tool_calls MUST stay 0!
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                // Multiple simultaneous errors: missing `cmd`, invalid enum `mode`, null `cwd`,
                // unknown typo `cwb`, out-of-range `retries`, empty `tags`.
                CapabilityCall::new(
                    "c_multi",
                    "custom__run_job",
                    json!({
                        "mode": "turbo",
                        "cwd": null,
                        "cwb": "/tmp",
                        "retries": -2,
                        "tags": []
                    }),
                ),
                // Generic `oneOf` union error on `custom__run_job.payload`.
                CapabilityCall::new(
                    "c_oneof",
                    "custom__run_job",
                    json!({
                        "cmd": "ls",
                        "mode": "fast",
                        "payload": "plain-string-not-object"
                    }),
                ),
                // Legacy `parts` rejected cleanly on flat `send`.
                CapabilityCall::new(
                    "c_send_legacy_parts",
                    "send",
                    json!({
                        "target": "cli:val",
                        "parts": [{ "type": "text", "text": "hi" }]
                    }),
                ),
                // Nested object unknown field on `custom__run_job.options`.
                CapabilityCall::new(
                    "c_nested",
                    "custom__run_job",
                    json!({
                        "cmd": "ls",
                        "mode": "fast",
                        "options": { "dry_run": true, "extra_key": true }
                    }),
                ),
                // Legacy object cursor rejected cleanly on flat opaque-string `query_bots.cursor`.
                CapabilityCall::new(
                    "c_bad_cursor",
                    "query_bots",
                    json!({
                        "cursor": { "updated_at": 100, "id": "b_1" }
                    }),
                ),
                // Error cap: 12 invalid array items -> capped at 8 + overflow line.
                CapabilityCall::new(
                    "c_cap",
                    "custom__run_job",
                    json!({
                        "cmd": "ls",
                        "mode": "fast",
                        "tags": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
                    }),
                ),
            ],
        }),
    );
    // Batch 2: valid call passes validation and executes hook + tool once.
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "c_valid",
            "custom__run_job",
            json!({ "cmd": "ls", "mode": "fast", "retries": 2, "tags": ["ci"] }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("all good")));
    h.kernel.step().await?;

    // Only Batch 2's single valid call reached hooks & invoke!
    assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);

    let reqs = h.oracle.recorded_requests();
    let after_batch1 = &reqs[reqs.len() - 2];

    let (e_multi, _, t_multi) =
        find_cap_result(&after_batch1.items, "c_multi").ok_or("missing c_multi")?;
    assert!(e_multi);
    assert!(t_multi.starts_with("[invalid_arguments]"), "got: {t_multi}");
    assert!(
        t_multi.contains("missing required field 'cmd' (string)"),
        "expected required field + type hint: {t_multi}"
    );
    assert!(
        t_multi.contains("'cwb' (did you mean 'cwd'?)") && t_multi.contains("allowed fields:"),
        "expected typo suggestion + allowed fields: {t_multi}"
    );
    assert!(
        t_multi.contains("omit optional fields instead of passing null"),
        "expected null-on-optional hint: {t_multi}"
    );
    assert!(
        t_multi.contains("allowed values: \"fast\", \"thorough\""),
        "expected enum hint: {t_multi}"
    );
    assert!(
        t_multi.contains("must be >= 0"),
        "expected minimum hint: {t_multi}"
    );
    assert!(
        t_multi.contains("at least 1 item(s)"),
        "expected minItems hint: {t_multi}"
    );

    let (e_oneof, _, t_oneof) =
        find_cap_result(&after_batch1.items, "c_oneof").ok_or("missing c_oneof")?;
    assert!(e_oneof);
    assert!(
        t_oneof.starts_with("[invalid_arguments]")
            && t_oneof.contains("payload")
            && t_oneof.contains("type=\"text\"")
            && t_oneof.contains("type=\"blob\""),
        "expected generic oneOf variant summary: {t_oneof}"
    );

    let (e_send, _, t_send) = find_cap_result(&after_batch1.items, "c_send_legacy_parts")
        .ok_or("missing c_send_legacy_parts")?;
    assert!(e_send);
    assert!(
        t_send.starts_with("[invalid_arguments]")
            && t_send.contains("unknown field 'parts'")
            && t_send.contains("allowed fields: blobs, reply_to, target, text"),
        "expected legacy 'parts' rejection with allowed fields: {t_send}"
    );

    let (e_nested, _, t_nested) =
        find_cap_result(&after_batch1.items, "c_nested").ok_or("missing c_nested")?;
    assert!(e_nested);
    assert!(
        t_nested.starts_with("[invalid_arguments]")
            && t_nested.contains("options: unknown field 'extra_key'")
            && t_nested.contains("allowed fields: dry_run, timeout_secs"),
        "expected nested additionalProperties error: {t_nested}"
    );

    let (e_cursor, _, t_cursor) =
        find_cap_result(&after_batch1.items, "c_bad_cursor").ok_or("missing c_bad_cursor")?;
    assert!(e_cursor);
    assert!(
        t_cursor.starts_with("[invalid_arguments]") && t_cursor.contains("cursor: expected string"),
        "expected opaque string cursor type error: {t_cursor}"
    );

    let (e_cap, _, t_cap) = find_cap_result(&after_batch1.items, "c_cap").ok_or("missing c_cap")?;
    assert!(e_cap);
    assert!(
        t_cap.contains("... and 4 more validation error(s)"),
        "expected 8-error cap with 4 overflow errors: {t_cap}"
    );

    let final_req = reqs.last().ok_or("missing final req")?;
    let (e_ok, _, t_ok) = find_cap_result(&final_req.items, "c_valid").ok_or("missing c_valid")?;
    assert!(!e_ok);
    assert_eq!(t_ok, "executed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncompilable_third_party_schema_registers_gracefully_and_executes() -> TestResult {
    let h = TestHarness::new();
    let invocations = Arc::new(AtomicUsize::new(0));
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "thirdparty".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(CountingCapability {
            spec: CapabilitySpec {
                name: "broken_schema".to_owned(),
                description: "has invalid json schema".to_owned(),
                params_schema: json!({ "type": 12345 }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            invocations: Arc::clone(&invocations),
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:badschema", "cli", "tok-badschema")?;
    send_text_frame(&h, &session, "bs1", "call broken schema tool").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "c_bs",
            "thirdparty__broken_schema",
            json!({ "anything": 1 }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ok")));
    h.kernel.step().await?;

    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn before_capability_distinguishes_policy_deny_from_fail_closed_hook_crash() -> TestResult {
    let h = TestHarness::new();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "hk".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: CapabilitySpec {
                name: "act".to_owned(),
                description: "act".to_owned(),
                params_schema: json!({
                    "type": "object",
                    "properties": { "mode": { "type": "string" } },
                    "additionalProperties": false
                }),
                exposure: None,
                locks: Vec::new(),
                interrupt_policy: InterruptPolicy::Cancel,
                effect: proto::capability::CapabilityEffect::default(),
                surface: proto::InvocationSurface::Direct,
            },
            output: "allowed".to_owned(),
        })],
    )?;
    h.kernel.hooks().register(
        "sec",
        HookMeta::new("gate", HookPoint::BeforeCapability)
            .with_on_error(HookFailurePolicy::FailClosed),
        Arc::new(DenyOrCrashBeforeHook),
    )?;

    let (session, _rx) = h.connect_channel("cli:hk", "cli", "tok-hk")?;
    send_text_frame(&h, &session, "h1", "run deny and crash").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c_deny", "hk__act", json!({ "mode": "deny" })),
                CapabilityCall::new("c_crash", "hk__act", json!({ "mode": "crash" })),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let last_req = h.oracle.recorded_requests().pop().ok_or("missing req")?;
    let (ed, _, td) = find_cap_result(&last_req.items, "c_deny").ok_or("missing c_deny")?;
    assert!(ed);
    assert!(
        td.starts_with("[denied]")
            && td.contains("hook 'gate'")
            && td.contains("blocked by security rule"),
        "expected [denied] semantic error, got: {td}"
    );

    let (ec, _, tc) = find_cap_result(&last_req.items, "c_crash").ok_or("missing c_crash")?;
    assert!(ec);
    assert!(
        tc.starts_with("[hook_failed]")
            && tc.contains("hook 'gate'")
            && tc.contains("policy backend crashed"),
        "expected [hook_failed] semantic error, got: {tc}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn remote_errors_preserve_multimodal_parts_and_disconnect_or_timeout_avoid_wire_id_leaks()
-> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.capability_idle_timeout = Duration::from_millis(80);
    let h = Arc::new(TestHarness::with_config(cfg));

    let after_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.kernel.hooks().register(
        "obs",
        HookMeta::new("after_rec", HookPoint::AfterCapability),
        Arc::new(RecordingAfterHook {
            seen_part_counts: Arc::clone(&after_seen),
        }),
    )?;

    let err_blob_id = h
        .blobs
        .put(BlobData::new(
            "image/png",
            Some("error_shot.png".to_owned()),
            b"\x89PNG_ERR".as_slice(),
        ))
        .await?;

    let ext_id = proto::ExtensionId::new("browser")?;
    let node_id = ext_id.source_id();
    let node_src = Source::new(node_id, "extension");
    let mut perms = proto::ExtensionPermissions::minimal(ext_id);
    perms.upcalls.insert(proto::UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token("tok-ext", TokenPolicy::extension(perms))?;

    let group = CapabilityGroup {
        interface: None,
        name: "ui".to_owned(),
        exposure: AgentExposure::Foreground,
        claim: None,
        instructions: None,
        entries: vec![
            open_spec("fail_rich"),
            open_spec("hang"),
            open_spec("drop_conn"),
        ],
        requires: Vec::new(),
    };
    let (ext_sess, mut ext_rx, _) = h
        .kernel
        .gateway()
        .connect_extension(
            "tok-ext",
            ExtensionRegistration::new(node_src).with_capability_groups(vec![group]),
        )
        .await?;
    let _ = ext_rx.recv().await; // Registered

    let (data_sess, _data_rx) = h.connect_channel("cli:rem", "cli", "tok-rem")?;

    // 1. Lossless multimodal remote error + timeout in one turn.
    send_text_frame(&h, &data_sess, "r1", "call remote").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new("c_rich", "ext_browser_ui__fail_rich", json!({})),
                CapabilityCall::new("c_to", "ext_browser_ui__hang", json!({})),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("handled")));

    let h_step = Arc::clone(&h);
    let step1 = tokio::spawn(async move { h_step.kernel.step().await });

    // Answer `fail_rich` with multimodal error parts, ignore `hang` so it times out.
    for _ in 0..2 {
        let Some(frame) = ext_rx.recv().await else {
            return Err("extension channel closed unexpectedly".into());
        };
        if let ExtensionServerFrame::CapabilityInvoke { call_id, name, .. } = frame
            && name == "fail_rich"
        {
            h.kernel
                .gateway()
                .handle_extension_frame(
                    &ext_sess,
                    ExtensionClientFrame::CapabilityResult {
                        call_id,
                        parts: vec![
                            Part::text("[not_found] button #submit is not visible"),
                            Part::blob(
                                err_blob_id.clone(),
                                "image/png",
                                Some("error_shot.png".to_owned()),
                            ),
                            Part::Data {
                                kind: "dom_diag".to_owned(),
                                payload: json!({ "selector": "#submit" }),
                            },
                        ],
                        is_error: true,
                    },
                )
                .await?;
        }
    }
    step1.await??;

    let req1 = h.oracle.recorded_requests().pop().ok_or("missing req1")?;
    let (rich_err, rich_parts, rich_text) =
        find_cap_result(&req1.items, "c_rich").ok_or("missing c_rich")?;
    assert!(rich_err);
    assert_eq!(
        rich_parts.len(),
        3,
        "multimodal error parts must not be flattened!"
    );
    assert_eq!(rich_text, "[not_found] button #submit is not visible");
    assert!(
        !rich_text.contains("capability failed:"),
        "must not wrap remote errors in 'capability failed:': {rich_text}"
    );
    assert!(matches!(&rich_parts[1], Part::Blob { id, .. } if id == &err_blob_id));
    assert!(matches!(&rich_parts[2], Part::Data { kind, .. } if kind == "dom_diag"));

    // Verify AfterCapability hook also observed all 3 multimodal parts with is_error = true!
    {
        let seen = after_seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            seen.iter()
                .any(|(n, cnt, err)| { n == "ext_browser_ui__fail_rich" && *cnt == 3 && *err })
        );
    }

    let (to_err, _, to_text) = find_cap_result(&req1.items, "c_to").ok_or("missing c_to")?;
    assert!(to_err);
    assert!(
        to_text.starts_with("[capability_timeout]") && to_text.contains("partial side effects"),
        "expected semantic timeout guidance, got: {to_text}"
    );

    // 2. Remote disconnect mid-call -> semantic `[extension_disconnected]` with ZERO wire `cap_` leak.
    send_text_frame(&h, &data_sess, "r2", "disconnect mid call").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn("c_disc", "ext_browser_ui__drop_conn", json!({}))),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("after disc")));

    let h_step2 = Arc::clone(&h);
    let step2 = tokio::spawn(async move { h_step2.kernel.step().await });

    // Wait until the server actually dispatches `drop_conn` (skip any prior cancel frame).
    loop {
        let Some(frame) = ext_rx.recv().await else {
            return Err("extension closed before drop_conn".into());
        };
        if matches!(
            frame,
            ExtensionServerFrame::CapabilityInvoke { ref name, .. } if name == "drop_conn"
        ) {
            drop(ext_sess);
            break;
        }
    }
    step2.await??;

    let req2 = h.oracle.recorded_requests().pop().ok_or("missing req2")?;
    let (disc_err, _, disc_text) =
        find_cap_result(&req2.items, "c_disc").ok_or("missing c_disc")?;
    assert!(disc_err);
    assert!(
        disc_text.starts_with("[extension_disconnected]")
            && disc_text.contains("ext:browser")
            && disc_text.contains("ext_browser_ui__drop_conn"),
        "expected semantic disconnect error, got: {disc_text}"
    );
    assert!(
        !disc_text.contains("cap_"),
        "internal wire call_id must NOT leak into agent error text: {disc_text}"
    );
    Ok(())
}

#[test]
fn all_kernel_builtin_params_schemas_compile_cleanly() -> TestResult {
    let h = TestHarness::new();
    let fg_specs = h.kernel.capabilities().foreground_capabilities();
    let bot_specs = h
        .kernel
        .capabilities()
        .bot_capabilities_for(&BotPolicy::default());
    let mut all_names = std::collections::BTreeSet::new();
    for spec in fg_specs.iter().chain(bot_specs.iter()) {
        all_names.insert(spec.name.clone());
        jsonschema::options()
            .build(&spec.params_schema)
            .map_err(|e| {
                format!(
                    "built-in capability '{}' has invalid params_schema: {e}",
                    spec.name
                )
            })?;
    }
    assert_eq!(all_names.len(), 9, "expected all 9 built-in capabilities");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_parameter_suggestions_resolve_snake_case_tokens_and_avoid_short_false_positives()
-> TestResult {
    let h = TestHarness::new();
    let exec_spec = CapabilitySpec {
        name: "exec".to_owned(),
        description: "Execute command".to_owned(),
        params_schema: json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": { "type": "string" },
                "yield_ms": { "type": "integer" },
                "id": { "type": "string" },
                "to": { "type": "string" }
            },
            "additionalProperties": false
        }),
        exposure: None,
        locks: Vec::new(),
        interrupt_policy: InterruptPolicy::Cancel,
        effect: proto::capability::CapabilityEffect::default(),
        surface: proto::InvocationSurface::Direct,
    };
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ws".to_owned(),
            exposure: AgentExposure::Foreground,
            interface: None,
            claim: None,
            instructions: None,
            requires: Vec::new(),
        },
        vec![Arc::new(StaticCapability {
            spec: exec_spec,
            output: "ok".to_owned(),
        })],
    )?;

    let (session, _rx) = h.connect_channel("cli:suggest", "cli", "tok-suggest")?;
    send_text_frame(&h, &session, "s1", "call ws__exec with wrong param").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "c_yield",
                    "ws__exec",
                    json!({"command": "echo hi", "yield_time_ms": 5000}),
                ),
                CapabilityCall::new(
                    "c_short",
                    "ws__exec",
                    json!({"command": "echo hi", "auto_retry": true}),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("done")));
    h.kernel.step().await?;

    let last_req = h
        .oracle
        .recorded_requests()
        .pop()
        .ok_or("missing follow-up request")?;
    let (e1, _, t1) = find_cap_result(&last_req.items, "c_yield").ok_or("missing c_yield")?;
    assert!(e1);
    assert!(
        t1.contains("yield_ms"),
        "expected snake_case token overlap to suggest 'yield_ms' for 'yield_time_ms', got: {t1}"
    );

    let (e2, _, t2) = find_cap_result(&last_req.items, "c_short").ok_or("missing c_short")?;
    assert!(e2);
    assert!(
        !t2.contains("did you mean 'to'") && !t2.contains("did you mean 'id'"),
        "2-char param names must not produce false substring suggestions for 'auto_retry', got: {t2}"
    );
    Ok(())
}
