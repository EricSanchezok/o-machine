// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{
    BotDetail, BotMountedScope, BotProcessBlock, BotProcessItem, BotRunState, BotThreadMessage,
    BotToolCall, BotToolStatus, BotUsageSummary, ChatMessageRole, ChatPart, MessageOrigin,
    MessageOriginKind,
};
use o_machine_homie_core::runtime::{
    BotThreadState, classify_message_origin, merge_orphan_process_into_live, parse_profile_json,
    project_bot_timeline, strip_bot_attribution,
};
use proto::capability::CapabilityCall;
use proto::event::{
    AssistantTurn, Event, EventKind, EventStream, Part, ReasoningBlock, Source, StreamFrame,
};
use proto::{BotId, SourceId};
use serde_json::json;

use crate::TestResult;

fn bot_event(
    id: u64,
    source: Option<Source>,
    kind: EventKind,
    created_at: i64,
) -> TestResult<Event> {
    Ok(Event {
        id,
        stream: EventStream::Bot(BotId::new("bot_1")?),
        source,
        kind,
        interrupted: false,
        idempotency_key: None,
        reply_to: None,
        created_at,
    })
}

fn call(id: &str, name: &str, path: &str) -> CapabilityCall {
    CapabilityCall {
        call_id: id.to_owned(),
        name: name.to_owned(),
        args: json!({ "path": path }),
        args_parse_error: None,
    }
}

fn reasoning(text: &str) -> ReasoningBlock {
    ReasoningBlock {
        text: Some(text.to_owned()),
        signature: None,
    }
}

#[test]
fn strip_bot_attribution_removes_kernel_routing_headers_only() {
    let fg = vec![Part::text("[from: foreground]\n检查仓库状态")];
    assert_eq!(strip_bot_attribution(&fg), vec![Part::text("检查仓库状态")]);

    let sibling = vec![Part::text("[from: bot:bot_2 (mac-scout)] 运行日志如下")];
    assert_eq!(
        strip_bot_attribution(&sibling),
        vec![Part::text("运行日志如下")]
    );

    let separate_header = vec![
        Part::text("[source: control:homie (control)]"),
        Part::text("帮我看下报错"),
    ];
    assert_eq!(
        strip_bot_attribution(&separate_header),
        vec![Part::text("帮我看下报错")]
    );

    let plain = vec![Part::text("普通消息 [不是路由前缀]")];
    assert_eq!(strip_bot_attribution(&plain), plain);
}

fn cap_ok(id: u64, call_id: &str, text: &str, created_at: i64) -> TestResult<Event> {
    bot_event(
        id,
        None,
        EventKind::CapabilityResult {
            call_id: call_id.to_owned(),
            parts: vec![Part::text(text)],
            is_error: false,
        },
        created_at,
    )
}

fn build_interleaved_bot_events() -> TestResult<Vec<Event>> {
    let op_source = Source::new(SourceId::new("control:homie")?, "control");
    Ok(vec![
        bot_event(
            1,
            Some(op_source),
            EventKind::User {
                parts: vec![Part::text(
                    "[source: control:homie (control)]\n排查并修复路由",
                )],
            },
            1_000,
        )?,
        // Step 1: reasoning₁ -> text₁ -> tool₁
        bot_event(
            2,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("先读一下路由代码")],
                parts: vec![Part::text("我先看下代码")],
                calls: vec![call("c1", "ext_ws__read_file", "mod.rs")],
            }),
            3_100,
        )?,
        cap_ok(3, "c1", "fn is_workspace_group()", 3_140)?,
        // Step 2: reasoning₂ -> tool₂, tool₃ (no visible text)
        bot_event(
            4,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("定位到问题，跑个单测确认")],
                parts: vec![],
                calls: vec![
                    call("c2", "ext_ws__grep", "is_workspace_group"),
                    call("c3", "ext_ws__exec", "cargo test"),
                ],
            }),
            7_000,
        )?,
        cap_ok(5, "c2", "2 hits", 7_020)?,
        cap_ok(6, "c3", "1 failed", 8_400)?,
        // Step 3: reasoning₃ -> text₂ -> tool₄, tool₅, tool₆
        bot_event(
            7,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("单测复现成功，开始修改")],
                parts: vec![Part::text("找到根因了，我来修改")],
                calls: vec![
                    call("c4", "ext_ws__edit", "mod.rs"),
                    call("c5", "ext_ws__edit", "extension.rs"),
                    call("c6", "ext_ws__exec", "cargo test"),
                ],
            }),
            17_400,
        )?,
        cap_ok(8, "c4", "ok", 17_500)?,
        cap_ok(9, "c5", "ok", 17_600)?,
        cap_ok(10, "c6", "36 passed", 22_000)?,
        // Step 4: reasoning₄ -> text₃
        bot_event(
            11,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("全部测试全绿，可以汇报")],
                parts: vec![Part::text("已经全部修好了")],
                calls: vec![],
            }),
            26_000,
        )?,
    ])
}

#[test]
fn project_bot_timeline_preserves_interleaved_text_and_chronological_process_blocks() -> TestResult
{
    let events = build_interleaved_bot_events()?;

    let msgs = project_bot_timeline(&events, Some("control:homie"), |_| None);
    // Expect: User + 3 uncollapsed assistant text beats (each carrying its preceding process block).
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[0].role, ChatMessageRole::User);
    assert_eq!(msgs[0].origin, None);
    assert_eq!(
        msgs[0].parts,
        vec![ChatPart::Text {
            text: "排查并修复路由".to_owned()
        }]
    );

    // Beat 1: pure single reasoning (2.1s) -> text₁
    assert_eq!(
        msgs[1].parts,
        vec![ChatPart::Text {
            text: "我先看下代码".to_owned()
        }]
    );
    let b1 = msgs[1].process.as_ref().ok_or("expected block 1")?;
    assert_eq!(b1.duration_ms, Some(2_100));
    assert_eq!(b1.items.len(), 1);
    assert!(matches!(
        &b1.items[0],
        BotProcessItem::Reasoning { text, duration_ms: Some(2_100), .. } if text == "先读一下路由代码"
    ));

    // Beat 2: [tool₁, reasoning₂, tool₂, tool₃, reasoning₃] (14.3s) -> text₂
    assert_eq!(
        msgs[2].parts,
        vec![ChatPart::Text {
            text: "找到根因了，我来修改".to_owned()
        }]
    );
    let b2 = msgs[2].process.as_ref().ok_or("expected block 2")?;
    assert_eq!(b2.duration_ms, Some(14_300));
    assert_eq!(b2.items.len(), 5);
    assert!(matches!(
        &b2.items[0],
        BotProcessItem::ToolCall { call } if call.call_id == "c1" && call.duration_ms == Some(40) && call.status == BotToolStatus::Ok
    ));
    assert!(matches!(
        &b2.items[1],
        BotProcessItem::Reasoning { text, duration_ms: Some(3_860), .. } if text == "定位到问题，跑个单测确认"
    ));
    assert!(matches!(
        &b2.items[2],
        BotProcessItem::ToolCall { call } if call.call_id == "c2" && call.duration_ms == Some(20)
    ));
    assert!(matches!(
        &b2.items[3],
        BotProcessItem::ToolCall { call } if call.call_id == "c3" && call.duration_ms == Some(1_400)
    ));
    assert!(matches!(
        &b2.items[4],
        BotProcessItem::Reasoning { text, duration_ms: Some(9_000), .. } if text == "单测复现成功，开始修改"
    ));

    // Beat 3: [tool₄, tool₅, tool₆, reasoning₄] (8.6s) -> text₃
    assert_eq!(
        msgs[3].parts,
        vec![ChatPart::Text {
            text: "已经全部修好了".to_owned()
        }]
    );
    let b3 = msgs[3].process.as_ref().ok_or("expected block 3")?;
    assert_eq!(b3.duration_ms, Some(8_600));
    assert_eq!(b3.items.len(), 4);
    assert!(matches!(&b3.items[0], BotProcessItem::ToolCall { call } if call.call_id == "c4"));
    assert!(matches!(&b3.items[1], BotProcessItem::ToolCall { call } if call.call_id == "c5"));
    assert!(matches!(&b3.items[2], BotProcessItem::ToolCall { call } if call.call_id == "c6"));
    assert!(matches!(
        &b3.items[3],
        BotProcessItem::Reasoning { text, duration_ms: Some(4_000), .. } if text == "全部测试全绿，可以汇报"
    ));
    Ok(())
}

#[test]
fn project_bot_timeline_flushes_foreground_delegated_tool_only_turns() -> TestResult {
    let fg_source = Source::new(SourceId::new("foreground")?, "foreground");
    let events = vec![
        bot_event(
            5,
            Some(fg_source),
            EventKind::User {
                parts: vec![Part::text("[from: foreground]\n汇报磁盘空间")],
            },
            2_000,
        )?,
        bot_event(
            6,
            None,
            EventKind::Assistant(AssistantTurn {
                parts: vec![],
                reasoning: vec![],
                calls: vec![CapabilityCall {
                    call_id: "c2".to_owned(),
                    name: "talk".to_owned(),
                    args: json!({ "to": "foreground", "text": "剩余 120GB" }),
                    args_parse_error: None,
                }],
            }),
            2_100,
        )?,
        bot_event(
            7,
            None,
            EventKind::CapabilityResult {
                call_id: "c2".to_owned(),
                parts: vec![Part::text("delivered")],
                is_error: true,
            },
            2_120,
        )?,
    ];

    let msgs = project_bot_timeline(&events, Some("control:homie"), |_| None);
    assert_eq!(msgs.len(), 2);
    assert_eq!(
        msgs[0].origin,
        Some(MessageOrigin {
            kind: MessageOriginKind::Foreground,
            label: None,
        })
    );
    assert_eq!(msgs[1].role, ChatMessageRole::Assistant);
    assert!(msgs[1].parts.is_empty());
    let process = msgs[1]
        .process
        .as_ref()
        .ok_or("expected trailing orphan process block")?;
    assert_eq!(process.duration_ms, Some(20));
    assert_eq!(process.items.len(), 1);
    assert!(matches!(
        &process.items[0],
        BotProcessItem::ToolCall { call } if call.name == "talk" && call.status == BotToolStatus::Error && call.duration_ms == Some(20)
    ));
    Ok(())
}

#[test]
fn merge_orphan_process_into_live_keeps_single_continuous_block_without_duplicates() -> TestResult {
    let mut messages = vec![
        BotThreadMessage {
            id: "ev-1".to_owned(),
            event_id: Some(1),
            role: ChatMessageRole::User,
            origin: None,
            parts: vec![ChatPart::Text {
                text: "检查项目".to_owned(),
            }],
            process: None,
            timestamp_ms: 1_000,
        },
        BotThreadMessage {
            id: "ev-process-2".to_owned(),
            event_id: Some(2),
            role: ChatMessageRole::Assistant,
            origin: None,
            parts: vec![],
            process: Some(BotProcessBlock {
                turn_id: None,
                items: vec![BotProcessItem::ToolCall {
                    call: BotToolCall {
                        call_id: "c1".to_owned(),
                        name: "ext_ws__read_file".to_owned(),
                        args_summary: "Cargo.toml".to_owned(),
                        args_json: "{}".to_owned(),
                        status: BotToolStatus::Ok,
                        output_summary: Some("ok".to_owned()),
                        output_text: Some("ok".to_owned()),
                        duration_ms: Some(35),
                    },
                }],
                started_at_ms: Some(1_100),
                duration_ms: Some(35),
                active_capability: None,
                last_error: None,
            }),
            timestamp_ms: 1_135,
        },
    ];

    let live = Some(BotProcessBlock {
        turn_id: Some(9),
        items: vec![
            // Duplicate call_id that already committed in orphan must be deduplicated cleanly.
            BotProcessItem::ToolCall {
                call: BotToolCall {
                    call_id: "c1".to_owned(),
                    name: "ext_ws__read_file".to_owned(),
                    args_summary: "Cargo.toml".to_owned(),
                    args_json: "{}".to_owned(),
                    status: BotToolStatus::Running,
                    output_summary: None,
                    output_text: None,
                    duration_ms: None,
                },
            },
            BotProcessItem::Reasoning {
                id: "live-r-1".to_owned(),
                text: "继续跑单测".to_owned(),
                duration_ms: None,
            },
            BotProcessItem::ToolCall {
                call: BotToolCall {
                    call_id: "c2".to_owned(),
                    name: "ext_ws__exec".to_owned(),
                    args_summary: "cargo test".to_owned(),
                    args_json: "{}".to_owned(),
                    status: BotToolStatus::Running,
                    output_summary: None,
                    output_text: None,
                    duration_ms: None,
                },
            },
        ],
        started_at_ms: Some(2_000),
        duration_ms: None,
        active_capability: Some("ext_ws__exec".to_owned()),
        last_error: None,
    });

    let merged =
        merge_orphan_process_into_live(&mut messages, live).ok_or("expected merged block")?;
    assert_eq!(messages.len(), 1, "trailing orphan must be popped cleanly");
    assert_eq!(merged.started_at_ms, Some(1_100));
    assert_eq!(merged.duration_ms, None);
    assert_eq!(merged.active_capability.as_deref(), Some("ext_ws__exec"));
    assert_eq!(merged.items.len(), 3);
    assert!(matches!(
        &merged.items[0],
        BotProcessItem::ToolCall { call } if call.call_id == "c1" && call.status == BotToolStatus::Ok
    ));
    assert!(matches!(
        &merged.items[1],
        BotProcessItem::Reasoning { id, .. } if id == "live-r-1"
    ));
    assert!(matches!(
        &merged.items[2],
        BotProcessItem::ToolCall { call } if call.call_id == "c2" && call.status == BotToolStatus::Running
    ));
    Ok(())
}

#[test]
fn parse_profile_json_handles_fences_quotes_and_utf8_cjk_bounds() -> TestResult {
    let fenced = "```json\n{\"name\": \"「排查中文文件名上传。」\", \"role\": \"诊断并修复文件上传编码问题\"}\n```";
    let (name, role) = parse_profile_json(fenced).ok_or("valid fenced json")?;
    assert_eq!(name, "排查中文文件名上传");
    assert_eq!(role, "诊断并修复文件上传编码问题");

    let huge = format!(
        r#"{{"name": "{}", "role": "{}"}}"#,
        "超长标题".repeat(20),
        "详细职责描述".repeat(30)
    );
    let (bounded_name, bounded_role) = parse_profile_json(&huge).ok_or("bounded json")?;
    assert!(bounded_name.len() <= 48);
    assert!(bounded_role.len() <= 120);
    assert!(!bounded_name.is_empty());
    assert!(!bounded_role.is_empty());

    assert!(parse_profile_json("not json at all").is_none());
    assert!(parse_profile_json(r#"{"name": "", "role": "ok"}"#).is_none());
    Ok(())
}

#[test]
fn classify_message_origin_distinguishes_self_cli_clients_bots_and_scheduler() -> TestResult {
    let self_id = Some("control:homie-mac");

    // Current Homie client stays silent (`None`).
    let self_src = Source::new(SourceId::new("control:homie-mac")?, "control");
    assert_eq!(classify_message_origin(self_id, Some(&self_src), &[]), None);

    // External CLI client (`cli:*` with `kind: "control"` and `meta["label"]`).
    let mut cli_src = Source::new(SourceId::new("cli:eric-macbook-pro-des")?, "control");
    cli_src
        .meta
        .insert("label".to_owned(), json!("Eric-MacBook-Pro-DES"));
    assert_eq!(
        classify_message_origin(self_id, Some(&cli_src), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::Cli,
            label: Some("Eric-MacBook-Pro-DES".to_owned()),
        })
    );

    // Another paired control client (non-CLI).
    let mut other_ctrl = Source::new(SourceId::new("control:homie-ipad")?, "control");
    other_ctrl
        .meta
        .insert("label".to_owned(), json!("Eric 的 iPad"));
    assert_eq!(
        classify_message_origin(self_id, Some(&other_ctrl), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::ExternalClient,
            label: Some("Eric 的 iPad".to_owned()),
        })
    );

    // Sibling Bot with name parsed from kernel routing header when `meta` omits `bot_name`.
    let bot_src = Source::new(SourceId::new("bot:bot_2")?, "bot");
    let bot_parts = vec![Part::text("[from: bot:bot_2 (mac-scout)]\n日志汇总")];
    assert_eq!(
        classify_message_origin(self_id, Some(&bot_src), &bot_parts),
        Some(MessageOrigin {
            kind: MessageOriginKind::Bot,
            label: Some("mac-scout".to_owned()),
        })
    );

    // Scheduler extension (`ext:scheduler`) and cron trigger.
    let sched_src = Source::new(SourceId::new("ext:scheduler")?, "extension");
    assert_eq!(
        classify_message_origin(self_id, Some(&sched_src), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::Scheduler,
            label: None,
        })
    );
    let mut cron_src = Source::new(SourceId::new("cron:daily")?, "cron");
    cron_src
        .meta
        .insert("job_name".to_owned(), json!("每日巡检"));
    assert_eq!(
        classify_message_origin(self_id, Some(&cron_src), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::Scheduler,
            label: Some("每日巡检".to_owned()),
        })
    );

    // Non-scheduler extension strips `ext:` prefix cleanly.
    let ext_src = Source::new(SourceId::new("ext:memory")?, "extension");
    assert_eq!(
        classify_message_origin(self_id, Some(&ext_src), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::Extension,
            label: Some("memory".to_owned()),
        })
    );

    // Kernel/system trigger.
    let sys_src = Source::new(SourceId::new("kernel")?, "kernel");
    assert_eq!(
        classify_message_origin(self_id, Some(&sys_src), &[]),
        Some(MessageOrigin {
            kind: MessageOriginKind::System,
            label: None,
        })
    );
    Ok(())
}

fn sample_bot_detail(status: BotRunState) -> BotDetail {
    BotDetail {
        id: "bot_1".to_owned(),
        owner: None,
        name: "emily".to_owned(),
        role: "Minecraft helper".to_owned(),
        instructions: None,
        model: None,
        reasoning_effort: None,
        project: None,
        mounted_scope: BotMountedScope::All,
        status,
        status_note: None,
        total_usage: BotUsageSummary::default(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

#[test]
fn bot_thread_snapshot_omits_phantom_thinking_after_terminal_assistant_commit() -> TestResult {
    let mut thread = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );

    // 1. Freshly running Bot with no committed events shows the "思考中" placeholder.
    assert!(
        thread.snapshot().live_process.is_some(),
        "empty running thread must show thinking placeholder"
    );

    // 2. Running Bot whose latest committed event is a User message still shows "思考中".
    let user_ev = bot_event(
        1,
        None,
        EventKind::User {
            parts: vec![Part::text("帮我看下基地坐标")],
        },
        1_100,
    )?;
    thread.ingest_events(&[user_ev], None);
    assert!(thread.snapshot().live_process.is_some());

    // 3. Mid-turn Assistant step with tool calls and CapabilityResult both preserve "思考中".
    let tool_step = bot_event(
        2,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![reasoning("checking position")],
            parts: vec![],
            calls: vec![call("c1", "ext_embodied__status", "")],
        }),
        1_200,
    )?;
    thread.ingest_events(&[tool_step], None);
    assert!(thread.snapshot().live_process.is_some());

    let tool_res = cap_ok(3, "c1", "x=10,y=64,z=-5", 1_300)?;
    thread.ingest_events(&[tool_res], None);
    assert!(thread.snapshot().live_process.is_some());

    // 4. Final no-call Assistant reply committed BEFORE `BotStatusChanged(Idle)` arrives:
    //    `live_process` must immediately become `None` (zero phantom "思考中" flicker/hang).
    let final_reply = bot_event(
        4,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![],
            parts: vec![Part::text("当前基地在 (10, 64, -5)，周围安全。")],
            calls: vec![],
        }),
        1_400,
    )?;
    thread.ingest_events(&[final_reply], None);
    let snap = thread.snapshot();
    assert_eq!(snap.detail.status, BotRunState::Running);
    assert!(
        snap.live_process.is_none(),
        "terminal Assistant reply must not synthesize a phantom thinking block while Idle is in flight"
    );

    // 5. If the user sends a follow-up (optimistic user pending) while Running, "思考中" resumes.
    thread.record_optimistic_user(
        "opt-1".to_owned(),
        vec![ChatPart::Text {
            text: "顺便看看箱子".to_owned(),
        }],
    );
    assert!(
        thread.snapshot().live_process.is_some(),
        "pending optimistic user message must restore thinking placeholder"
    );

    // 6. Settling to Idle then receiving an async `Signal::BotUpdated` status_note refinement
    //    updates `detail.status_note` cleanly without resurrecting `live_process`.
    thread.update_live_summary(None, None, BotRunState::Idle, Some("当前基地在..."), 1_500);
    let idle_snap = thread.snapshot();
    assert_eq!(idle_snap.detail.status, BotRunState::Idle);
    assert_eq!(
        idle_snap.detail.status_note.as_deref(),
        Some("当前基地在...")
    );
    assert!(idle_snap.live_process.is_none());

    thread.update_live_summary(
        Some("emily"),
        Some("Minecraft helper"),
        BotRunState::Idle,
        Some("已汇报基地坐标 (10, 64, -5)"),
        1_500,
    );
    let refined_snap = thread.snapshot();
    assert_eq!(
        refined_snap.detail.status_note.as_deref(),
        Some("已汇报基地坐标 (10, 64, -5)")
    );
    assert!(refined_snap.live_process.is_none());
    Ok(())
}

#[test]
fn extract_project_ref_defaults_omitted_or_blank_workspace_id() {
    use std::collections::BTreeMap;

    use o_machine_homie_core::contract::BotProjectRef;
    use o_machine_homie_core::runtime::{
        LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, extract_project_ref,
    };

    let mut labels = BTreeMap::new();
    labels.insert(LABEL_WORKSPACE_NODE.to_owned(), "workspace".to_owned());
    assert_eq!(
        extract_project_ref(&labels),
        Some(BotProjectRef {
            node: "workspace".to_owned(),
            workspace_id: "default".to_owned(),
        })
    );

    labels.insert(LABEL_WORKSPACE_ID.to_owned(), "   ".to_owned());
    assert_eq!(
        extract_project_ref(&labels),
        Some(BotProjectRef {
            node: "workspace".to_owned(),
            workspace_id: "default".to_owned(),
        })
    );

    labels.insert(LABEL_WORKSPACE_ID.to_owned(), "o-machine".to_owned());
    assert_eq!(
        extract_project_ref(&labels),
        Some(BotProjectRef {
            node: "workspace".to_owned(),
            workspace_id: "o-machine".to_owned(),
        })
    );
}

fn sample_policy_patch_fixture() -> Result<
    (
        proto::store::BotRecord,
        Vec<o_machine_homie_core::contract::BotCapabilityGroupItem>,
        o_machine_homie_core::contract::BotPatchInput,
    ),
    Box<dyn std::error::Error>,
> {
    use std::collections::BTreeMap;

    use o_machine_homie_core::contract::{
        BotCapabilityGroupItem, BotPatchInput, OracleEffortOverridePatch, OracleModelOverridePatch,
    };
    use proto::policy::{BotPolicy, BotPolicyLayer, MOUNT_POLICY_LAYER, PolicyRule};
    use proto::store::{BotRecord, BotStatus};
    use proto::telemetry::UsageSummary;

    let mut mount_layer = BotPolicyLayer::mount_groups(["ext_workspace_ws", "ext_embodied_mc"]);
    mount_layer.skills = Some(PolicyRule::allow_skills(["minecraft-builder"]));
    let mut layers = BTreeMap::new();
    layers.insert(MOUNT_POLICY_LAYER.to_owned(), mount_layer);

    let record = BotRecord {
        id: BotId::new("bot_1")?,
        owner: None,
        name: "emily".to_owned(),
        role: "Minecraft helper".to_owned(),
        instructions: None,
        policy: BotPolicy {
            layers,
            in_roster: true,
        },
        model: None,
        reasoning_effort: None,
        labels: BTreeMap::new(),
        status: BotStatus::Idle,
        status_note: None,
        anchor: None,
        compacted_through_id: 0,
        compacted_summary: None,
        total_usage: UsageSummary::default(),
        created_at: 1_000,
        updated_at: 1_000,
    };
    let catalog = vec![
        BotCapabilityGroupItem {
            name: "ext_workspace_ws".to_owned(),
            owner: Some("ext:workspace".to_owned()),
            interface: Some("workspace@1.0".to_owned()),
            claim: None,
            tool_count: 5,
            is_workspace: true,
        },
        BotCapabilityGroupItem {
            name: "ext_embodied_mc".to_owned(),
            owner: Some("ext:embodied".to_owned()),
            interface: Some("embodied@1.0".to_owned()),
            claim: None,
            tool_count: 4,
            is_workspace: false,
        },
        BotCapabilityGroupItem {
            name: "ext_todo_todo".to_owned(),
            owner: Some("ext:todo".to_owned()),
            interface: Some("todo@1.0".to_owned()),
            claim: None,
            tool_count: 3,
            is_workspace: false,
        },
    ];
    let base_input = BotPatchInput {
        bot_id: "bot_1".to_owned(),
        name: None,
        role: None,
        instructions: None,
        clear_instructions: false,
        project: None,
        clear_project: false,
        capability_groups: None,
        clear_capability_restriction: false,
        model: OracleModelOverridePatch::Unchanged,
        reasoning_effort: OracleEffortOverridePatch::Unchanged,
    };
    Ok((record, catalog, base_input))
}

#[test]
fn compute_bot_policy_patch_preserves_skills_and_untouched_workspace() -> TestResult {
    use o_machine_homie_core::contract::BotPatchInput;
    use o_machine_homie_core::runtime::compute_bot_policy_patch;
    use proto::policy::{MOUNT_POLICY_LAYER, PolicyRule};

    let (base_record, catalog, base_input) = sample_policy_patch_fixture()?;

    // 1. Adding a non-workspace group on an unbound Bot preserves existing `skills` AND
    //    existing `ext_workspace_ws`.
    let patch_input = BotPatchInput {
        capability_groups: Some(vec![
            "ext_embodied_mc".to_owned(),
            "ext_todo_todo".to_owned(),
        ]),
        ..base_input.clone()
    };
    let patch = compute_bot_policy_patch(&patch_input, &base_record, None, &catalog)
        .ok_or("policy patch expected")?;
    let mut updated_policy = base_record.policy.clone();
    updated_policy.apply_patch(&patch);
    let updated_layer = updated_policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .ok_or("mount layer preserved")?;
    assert_eq!(
        updated_layer.skills,
        Some(PolicyRule::allow_skills(["minecraft-builder"])),
        "skills rule in mount layer must be preserved"
    );
    assert_eq!(
        updated_policy.mounted_groups_summary(),
        proto::policy::MountedScope::AllowList(vec![
            "ext_workspace_ws".to_owned(),
            "ext_embodied_mc".to_owned(),
            "ext_todo_todo".to_owned(),
        ])
    );

    // 2. Clearing capability restriction preserves `skills` in the `"mount"` layer.
    let clear_caps = BotPatchInput {
        clear_capability_restriction: true,
        ..base_input
    };
    let patch = compute_bot_policy_patch(&clear_caps, &base_record, None, &catalog)
        .ok_or("policy patch expected")?;
    let mut cleared = base_record.policy.clone();
    cleared.apply_patch(&patch);
    assert_eq!(
        cleared
            .layers
            .get(MOUNT_POLICY_LAYER)
            .and_then(|l| l.skills.as_ref()),
        Some(&PolicyRule::allow_skills(["minecraft-builder"]))
    );
    assert_eq!(
        cleared.mounted_groups_summary(),
        proto::policy::MountedScope::All
    );
    Ok(())
}

#[test]
fn compute_bot_policy_patch_strips_offline_previous_workspace_node_group() -> TestResult {
    use o_machine_homie_core::contract::{BotPatchInput, BotProjectRef};
    use o_machine_homie_core::runtime::{
        LABEL_WORKSPACE_ID, LABEL_WORKSPACE_NODE, compute_bot_policy_patch,
    };
    use proto::policy::{BotPolicyLayer, MOUNT_POLICY_LAYER};

    let (mut base_record, catalog, base_input) = sample_policy_patch_fixture()?;
    base_record
        .labels
        .insert(LABEL_WORKSPACE_NODE.to_owned(), "old-mac".to_owned());
    base_record
        .labels
        .insert(LABEL_WORKSPACE_ID.to_owned(), "repo".to_owned());
    base_record.policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer::mount_groups(["ext_old-mac_ws", "ext_todo_todo"]),
    );
    let next_proj = BotProjectRef {
        node: "workspace".to_owned(),
        workspace_id: "default".to_owned(),
    };
    let switch_input = BotPatchInput {
        project: Some(next_proj.clone()),
        ..base_input
    };
    let patch = compute_bot_policy_patch(&switch_input, &base_record, Some(&next_proj), &catalog)
        .ok_or("policy patch expected")?;
    let mut switched = base_record.policy.clone();
    switched.apply_patch(&patch);
    assert_eq!(
        switched.mounted_groups_summary(),
        proto::policy::MountedScope::AllowList(vec![
            "ext_workspace_ws".to_owned(),
            "ext_todo_todo".to_owned(),
        ])
    );
    Ok(())
}

#[test]
fn open_running_bot_anchors_live_clock_on_current_turn_not_yesterday_reply() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut detail = sample_bot_detail(BotRunState::Running);
    detail.updated_at_ms = t_today + 3_000;
    let mut thread = BotThreadState::new(detail, "control:homie-mac".to_owned());

    // Live frame arrives during `events_before` await before historical page returns.
    assert!(thread.apply_stream_frame(
        42,
        &StreamFrame::CapabilityCall {
            call_id: "c-live".to_owned(),
            name: "ext_mcp__notion-query-data-sources".to_owned(),
            args: json!({ "query": "work" }),
        },
    ));

    let page = vec![
        bot_event(
            10,
            None,
            EventKind::User {
                parts: vec![Part::text("昨日巡检")],
            },
            t_yesterday,
        )?,
        bot_event(
            11,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![],
                parts: vec![Part::text("昨日总结完毕")],
                calls: vec![],
            }),
            t_yesterday + 10_000,
        )?,
        bot_event(
            12,
            None,
            EventKind::User {
                parts: vec![Part::text("今日巡检")],
            },
            t_today,
        )?,
        bot_event(
            13,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("querying notion")],
                parts: vec![],
                calls: vec![call("c-1", "ext_mcp__notion-search", "工作记录")],
            }),
            t_today + 1_500,
        )?,
        cap_ok(14, "c-1", "ok", t_today + 2_200)?,
    ];
    let _ = thread.ingest_events(&page, Some(true));

    let snap = thread.snapshot();
    let live = snap
        .live_process
        .as_ref()
        .ok_or("expected active merged live process block")?;
    assert_eq!(
        live.started_at_ms,
        Some(t_today),
        "live clock must anchor on today's User event, never yesterday's visible reply"
    );
    assert_eq!(live.items.len(), 3);

    // Scrolling up to load an even older history page while streaming must never touch
    // `live_text` or rewind `live_process.started_at_ms`.
    assert!(thread.apply_stream_frame(
        42,
        &StreamFrame::Text {
            text: "正在汇总今日工作记录".to_owned(),
        },
    ));
    let older_page = vec![
        bot_event(
            1,
            None,
            EventKind::User {
                parts: vec![Part::text("上周巡检")],
            },
            t_yesterday - 7 * DAY_MS,
        )?,
        bot_event(
            2,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![],
                parts: vec![Part::text("上周总结完毕")],
                calls: vec![],
            }),
            t_yesterday - 7 * DAY_MS + 5_000,
        )?,
    ];
    let _ = thread.ingest_events(&older_page, Some(false));

    let after_scroll = thread.snapshot();
    assert_eq!(after_scroll.live_text, "正在汇总今日工作记录");
    assert_eq!(
        after_scroll.live_process.and_then(|b| b.started_at_ms),
        Some(t_today),
        "older history pagination must not clobber live clock"
    );
    Ok(())
}

#[test]
fn idle_bot_history_does_not_leak_yesterday_reply_clock_into_next_day_wake() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut idle_detail = sample_bot_detail(BotRunState::Idle);
    idle_detail.updated_at_ms = t_yesterday + 10_000;
    let mut thread = BotThreadState::new(idle_detail, "control:homie-mac".to_owned());
    let _ = thread.ingest_events(
        &[
            bot_event(
                10,
                None,
                EventKind::User {
                    parts: vec![Part::text("昨日任务")],
                },
                t_yesterday,
            )?,
            bot_event(
                11,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![Part::text("昨日已完成")],
                    calls: vec![],
                }),
                t_yesterday + 10_000,
            )?,
        ],
        Some(false),
    );

    thread.update_live_summary(None, None, BotRunState::Running, None, t_today);
    assert!(thread.apply_stream_frame(
        9,
        &StreamFrame::Reasoning {
            text: "starting today's task".to_owned(),
        },
    ));
    let before_user = thread
        .snapshot()
        .live_process
        .and_then(|b| b.started_at_ms)
        .ok_or("expected live start timestamp")?;
    assert!(
        before_user > t_yesterday + 60_000,
        "woken idle Bot must never inherit yesterday's reply timestamp ({before_user})"
    );

    let _ = thread.ingest_live_event(&bot_event(
        12,
        None,
        EventKind::User {
            parts: vec![Part::text("今日定时任务")],
        },
        t_today,
    )?);
    assert_eq!(
        thread.snapshot().live_process.and_then(|b| b.started_at_ms),
        Some(t_today),
        "live User event must anchor the newly woken turn cleanly"
    );
    Ok(())
}

#[test]
fn idle_bot_history_does_not_merge_yesterday_orphan_into_next_day_live_block() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut orphan_detail = sample_bot_detail(BotRunState::Idle);
    orphan_detail.updated_at_ms = t_yesterday + 5_000;
    let mut thread = BotThreadState::new(orphan_detail, "control:homie-mac".to_owned());
    let _ = thread.ingest_events(
        &[
            bot_event(
                20,
                None,
                EventKind::User {
                    parts: vec![Part::text("昨日纯工具汇报")],
                },
                t_yesterday,
            )?,
            bot_event(
                21,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![],
                    calls: vec![call("c-old", "talk", "foreground")],
                }),
                t_yesterday + 2_000,
            )?,
            cap_ok(22, "c-old", "delivered", t_yesterday + 2_100)?,
        ],
        Some(false),
    );

    thread.update_live_summary(None, None, BotRunState::Running, None, t_today);
    assert!(thread.apply_stream_frame(
        10,
        &StreamFrame::Reasoning {
            text: "today's fresh turn".to_owned(),
        },
    ));
    let snap = thread.snapshot();
    assert_eq!(
        snap.messages.len(),
        2,
        "yesterday's completed tool-only orphan must remain in history instead of merging into today's live block"
    );
    let live = snap.live_process.ok_or("expected today's live block")?;
    assert_eq!(live.items.len(), 1);
    assert!(
        live.started_at_ms
            .is_some_and(|ts| ts > t_yesterday + 60_000),
        "today's live block must not inherit yesterday's orphan started_at_ms ({:?})",
        live.started_at_ms
    );
    Ok(())
}

#[test]
fn live_intermediate_beat_advances_clock_and_terminal_reply_clears_anchor() -> TestResult {
    let mut thread = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );
    let _ = thread.ingest_live_event(&bot_event(
        1,
        None,
        EventKind::User {
            parts: vec![Part::text("查一下状态")],
        },
        10_000,
    )?);
    assert!(thread.apply_stream_frame(
        5,
        &StreamFrame::Reasoning {
            text: "beat 1 thinking".to_owned(),
        },
    ));
    assert_eq!(
        thread.snapshot().live_process.and_then(|b| b.started_at_ms),
        Some(10_000)
    );

    // Intermediate visible beat WITH calls advances Beat 2's clock anchor to 15_000.
    let _ = thread.ingest_live_event(&bot_event(
        2,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![reasoning("beat 1 thinking")],
            parts: vec![Part::text("我先调用工具核对一下")],
            calls: vec![call("c1", "ext_ws__exec", "status")],
        }),
        15_000,
    )?);
    assert_eq!(
        thread.snapshot().live_process.and_then(|b| b.started_at_ms),
        Some(15_000)
    );

    // Terminal no-call final reply clears live block and leaves no stale anchor.
    let _ = thread.ingest_live_event(&cap_ok(3, "c1", "ok", 16_000)?);
    let _ = thread.ingest_live_event(&bot_event(
        4,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![],
            parts: vec![Part::text("状态全部正常")],
            calls: vec![],
        }),
        25_000,
    )?);
    assert!(thread.snapshot().live_process.is_none());

    // A subsequent stream frame must never inherit the prior terminal reply's timestamp (25_000).
    assert!(thread.apply_stream_frame(
        6,
        &StreamFrame::Reasoning {
            text: "next turn thinking".to_owned(),
        },
    ));
    let next_started = thread
        .snapshot()
        .live_process
        .and_then(|b| b.started_at_ms)
        .ok_or("expected fresh started_at_ms after terminal reply")?;
    assert!(
        next_started > 25_000,
        "subsequent stream frame must not inherit prior terminal timestamp ({next_started})"
    );
    Ok(())
}

#[test]
fn project_bot_timeline_does_not_bleed_terminal_assistant_timestamp_into_subsequent_turn()
-> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let events = vec![
        bot_event(
            1,
            None,
            EventKind::User {
                parts: vec![Part::text("昨日")],
            },
            t_yesterday,
        )?,
        bot_event(
            2,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![],
                parts: vec![Part::text("昨日完毕")],
                calls: vec![],
            }),
            t_yesterday + 5_000,
        )?,
        // Even if a subsequent Assistant event appears without an intervening User event,
        // yesterday's terminal reply timestamp must not bleed into its duration.
        bot_event(
            3,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![reasoning("fresh step")],
                parts: vec![Part::text("今日汇报")],
                calls: vec![],
            }),
            t_today,
        )?,
    ];

    let msgs = project_bot_timeline(&events, Some("control:homie"), |_| None);
    let today_block = msgs[2]
        .process
        .as_ref()
        .ok_or("expected reasoning block on today's message")?;
    assert_eq!(
        today_block.duration_ms, None,
        "terminal assistant timestamp from prior turn must never produce a multi-hour duration"
    );
    Ok(())
}

#[test]
fn stale_duplicate_live_user_on_idle_bot_does_not_leak_clock() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut idle_detail = sample_bot_detail(BotRunState::Idle);
    idle_detail.updated_at_ms = t_yesterday + 5_000;
    let mut idle_thread = BotThreadState::new(idle_detail, "control:homie-mac".to_owned());
    let old_user = bot_event(
        12,
        None,
        EventKind::User {
            parts: vec![Part::text("昨日快问")],
        },
        t_yesterday,
    )?;
    let old_reply = bot_event(
        13,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![],
            parts: vec![Part::text("昨日快答")],
            calls: vec![],
        }),
        t_yesterday + 5_000,
    )?;
    let _ = idle_thread.ingest_events(&[old_user.clone(), old_reply], Some(false));
    let _ = idle_thread.ingest_live_event(&old_user);

    idle_thread.update_live_summary(None, None, BotRunState::Running, None, t_today);
    assert!(idle_thread.apply_stream_frame(
        21,
        &StreamFrame::Reasoning {
            text: "waking up today".to_owned(),
        },
    ));
    let woken_start = idle_thread
        .snapshot()
        .live_process
        .and_then(|b| b.started_at_ms)
        .ok_or("expected live started_at_ms on woken Bot")?;
    assert!(
        woken_start > t_yesterday + 60_000,
        "stale duplicate User event on Idle Bot must not leak yesterday's timestamp ({woken_start})"
    );
    Ok(())
}

#[test]
fn stale_duplicate_live_events_mid_turn_do_not_rewind_clock_or_wipe_live_text() -> TestResult {
    let mut active = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );
    let beat_user = bot_event(
        12,
        None,
        EventKind::User {
            parts: vec![Part::text("执行两步排查")],
        },
        10_000,
    )?;
    let beat_1 = bot_event(
        13,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![reasoning("beat 1")],
            parts: vec![Part::text("先跑第一步")],
            calls: vec![call("c1", "ext_ws__exec", "step1")],
        }),
        15_000,
    )?;
    let _ = active.ingest_events(
        &[
            beat_user.clone(),
            beat_1.clone(),
            cap_ok(14, "c1", "ok", 16_000)?,
        ],
        Some(false),
    );
    assert!(active.apply_stream_frame(
        30,
        &StreamFrame::Reasoning {
            text: "beat 2 reasoning".to_owned(),
        },
    ));
    assert!(active.apply_stream_frame(
        30,
        &StreamFrame::Text {
            text: "正在汇总第二步结果".to_owned(),
        },
    ));
    assert_eq!(
        active.snapshot().live_process.and_then(|b| b.started_at_ms),
        Some(15_000)
    );

    let _ = active.ingest_live_event(&beat_user);
    let _ = active.ingest_live_event(&beat_1);

    let after_dups = active.snapshot();
    assert_eq!(
        after_dups.live_text, "正在汇总第二步结果",
        "duplicate EventAppended(Assistant) must not wipe Beat 2's live_text"
    );
    let live = after_dups
        .live_process
        .ok_or("expected active Beat 2 live process block")?;
    assert_eq!(
        live.started_at_ms,
        Some(15_000),
        "duplicate EventAppended(User) must not rewind Beat 2's clock anchor"
    );
    assert!(
        live.items.iter().any(|item| matches!(
            item,
            BotProcessItem::Reasoning { text, .. } if text == "beat 2 reasoning"
        )),
        "duplicate EventAppended(Assistant) must not prune Beat 2's live reasoning"
    );
    Ok(())
}

#[test]
fn live_events_arriving_before_running_status_preserve_turn_anchor_and_orphan_merge() -> TestResult
{
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut idle_detail = sample_bot_detail(BotRunState::Idle);
    idle_detail.updated_at_ms = t_yesterday + 5_000;
    let mut thread = BotThreadState::new(idle_detail, "control:homie-mac".to_owned());
    let _ = thread.ingest_events(
        &[
            bot_event(
                10,
                None,
                EventKind::User {
                    parts: vec![Part::text("昨日巡检")],
                },
                t_yesterday,
            )?,
            bot_event(
                11,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![Part::text("昨日完成")],
                    calls: vec![],
                }),
                t_yesterday + 5_000,
            )?,
        ],
        Some(false),
    );

    // Per-Bot WS delivers User + Step 1 Assistant(calls) + CapabilityResult BEFORE Control WS
    // delivers `BotStatusChanged(Running)`.
    let _ = thread.ingest_live_event(&bot_event(
        12,
        None,
        EventKind::User {
            parts: vec![Part::text("今日巡检")],
        },
        t_today,
    )?);
    let _ = thread.ingest_live_event(&bot_event(
        13,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![reasoning("step 1 checking")],
            parts: vec![],
            calls: vec![call("c1", "ext_ws__exec", "status")],
        }),
        t_today + 500,
    )?);
    let _ = thread.ingest_live_event(&cap_ok(14, "c1", "ok", t_today + 700)?);

    // Control WS now catches up with `Running`, and Step 2 begins streaming.
    thread.update_live_summary(None, None, BotRunState::Running, None, t_today + 800);
    assert!(thread.apply_stream_frame(
        20,
        &StreamFrame::Reasoning {
            text: "step 2 analyzing".to_owned(),
        },
    ));

    let snap = thread.snapshot();
    assert_eq!(
        snap.messages.len(),
        3,
        "Step 1 committed orphan must merge into today's live process block instead of being water-marked as idle"
    );
    let live = snap
        .live_process
        .ok_or("expected merged live process block")?;
    assert_eq!(
        live.started_at_ms,
        Some(t_today),
        "live clock must keep today's User anchor across the two-socket race"
    );
    assert_eq!(live.items.len(), 3);
    assert!(matches!(
        &live.items[1],
        BotProcessItem::ToolCall { call } if call.call_id == "c1" && call.status == BotToolStatus::Ok
    ));
    assert!(matches!(
        &live.items[2],
        BotProcessItem::Reasoning { text, .. } if text == "step 2 analyzing"
    ));
    Ok(())
}

#[test]
fn silent_terminal_assistant_live_event_clears_live_state_and_anchor() -> TestResult {
    let mut live_thread = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );
    let _ = live_thread.ingest_live_event(&bot_event(
        1,
        None,
        EventKind::User {
            parts: vec![Part::text("静默执行")],
        },
        10_000,
    )?);
    assert!(live_thread.apply_stream_frame(
        5,
        &StreamFrame::Reasoning {
            text: "thinking".to_owned(),
        },
    ));
    assert!(live_thread.apply_stream_frame(
        5,
        &StreamFrame::Text {
            text: "partial draft".to_owned(),
        },
    ));
    let _ = live_thread.ingest_live_event(&bot_event(
        2,
        None,
        EventKind::Assistant(AssistantTurn {
            reasoning: vec![reasoning("finished without visible text")],
            parts: vec![],
            calls: vec![],
        }),
        14_000,
    )?);
    let snap = live_thread.snapshot();
    assert!(
        snap.live_text.is_empty(),
        "silent terminal AssistantTurn must clear live_text"
    );
    assert!(
        snap.live_process.is_none(),
        "silent terminal AssistantTurn must clear live_process"
    );
    assert!(live_thread.apply_stream_frame(
        6,
        &StreamFrame::Reasoning {
            text: "next turn".to_owned(),
        },
    ));
    let next_start = live_thread
        .snapshot()
        .live_process
        .and_then(|b| b.started_at_ms)
        .ok_or("expected fresh anchor after silent terminal turn")?;
    assert!(
        next_start > 14_000,
        "silent terminal turn must clear live_turn_started_at_ms ({next_start})"
    );
    Ok(())
}

#[test]
fn silent_terminal_assistant_reconnect_clears_stale_live_state() -> TestResult {
    let mut reconnect = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );
    let _ = reconnect.ingest_events(
        &[
            bot_event(
                1,
                None,
                EventKind::User {
                    parts: vec![Part::text("断线重连任务")],
                },
                10_000,
            )?,
            bot_event(
                2,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![],
                    calls: vec![call("c1", "talk", "foreground")],
                }),
                11_000,
            )?,
            cap_ok(3, "c1", "delivered", 12_000)?,
        ],
        Some(false),
    );
    assert!(reconnect.apply_stream_frame(
        7,
        &StreamFrame::Text {
            text: "stale text before disconnect".to_owned(),
        },
    ));
    let _ = reconnect.ingest_events(
        &[bot_event(
            4,
            None,
            EventKind::Assistant(AssistantTurn {
                reasoning: vec![],
                parts: vec![],
                calls: vec![],
            }),
            14_000,
        )?],
        Some(false),
    );
    let after_rehydrate = reconnect.snapshot();
    assert!(after_rehydrate.live_text.is_empty());
    assert!(after_rehydrate.live_process.is_none());
    Ok(())
}

#[test]
fn silent_terminal_assistant_bounds_active_turn_clock_anchor() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut bounded_detail = sample_bot_detail(BotRunState::Running);
    bounded_detail.updated_at_ms = t_today + 1_000;
    let mut bounded = BotThreadState::new(bounded_detail, "control:homie-mac".to_owned());
    let _ = bounded.ingest_events(
        &[
            bot_event(
                10,
                None,
                EventKind::User {
                    parts: vec![Part::text("昨日")],
                },
                t_yesterday,
            )?,
            bot_event(
                11,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![],
                    calls: vec![],
                }),
                t_yesterday + 2_000,
            )?,
            bot_event(
                12,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![],
                    calls: vec![call("c-now", "ext_ws__exec", "pwd")],
                }),
                t_today,
            )?,
        ],
        Some(false),
    );
    let bounded_start = bounded
        .snapshot()
        .live_process
        .and_then(|b| b.started_at_ms)
        .ok_or("expected active live process block")?;
    assert!(
        bounded_start >= t_today,
        "silent terminal AssistantTurn must prevent clock anchor from leaking back to yesterday ({bounded_start})"
    );
    Ok(())
}

#[test]
fn initial_open_preserves_live_reasoning_during_history_fetch() -> TestResult {
    const DAY_MS: i64 = 86_400_000;
    let t_yesterday: i64 = 1_700_000_000_000;
    let t_today: i64 = t_yesterday + DAY_MS;

    let mut detail = sample_bot_detail(BotRunState::Running);
    detail.updated_at_ms = t_today + 3_000;
    let mut thread = BotThreadState::new(detail, "control:homie-mac".to_owned());
    assert!(thread.apply_stream_frame(
        42,
        &StreamFrame::Reasoning {
            text: "today live reasoning during open_bot".to_owned(),
        },
    ));
    let _ = thread.ingest_events(
        &[
            bot_event(
                10,
                None,
                EventKind::User {
                    parts: vec![Part::text("昨日巡检")],
                },
                t_yesterday,
            )?,
            bot_event(
                11,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![Part::text("昨日完成")],
                    calls: vec![],
                }),
                t_yesterday + 10_000,
            )?,
            bot_event(
                12,
                None,
                EventKind::User {
                    parts: vec![Part::text("今日巡检")],
                },
                t_today,
            )?,
            bot_event(
                13,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![],
                    parts: vec![],
                    calls: vec![call("c-1", "ext_ws__exec", "status")],
                }),
                t_today + 1_000,
            )?,
            cap_ok(14, "c-1", "ok", t_today + 1_500)?,
        ],
        Some(true),
    );
    let live = thread
        .snapshot()
        .live_process
        .ok_or("expected active merged live process block")?;
    assert_eq!(live.started_at_ms, Some(t_today));
    assert!(
        live.items.iter().any(|item| matches!(
            item,
            BotProcessItem::Reasoning { text, .. } if text == "today live reasoning during open_bot"
        )),
        "initial open_bot history page must not wipe live StreamFrame::Reasoning arriving during await"
    );
    Ok(())
}

#[test]
fn initial_open_clears_live_state_when_latest_event_is_terminal_assistant() -> TestResult {
    let t_today: i64 = 1_700_086_400_000;

    let mut settled = BotThreadState::new(
        sample_bot_detail(BotRunState::Running),
        "control:homie-mac".to_owned(),
    );
    assert!(settled.apply_stream_frame(
        50,
        &StreamFrame::Reasoning {
            text: "almost done".to_owned(),
        },
    ));
    assert!(settled.apply_stream_frame(
        50,
        &StreamFrame::Text {
            text: "最终结论".to_owned(),
        },
    ));
    let _ = settled.ingest_events(
        &[
            bot_event(
                1,
                None,
                EventKind::User {
                    parts: vec![Part::text("给个结论")],
                },
                t_today,
            )?,
            bot_event(
                2,
                None,
                EventKind::Assistant(AssistantTurn {
                    reasoning: vec![reasoning("almost done")],
                    parts: vec![Part::text("最终结论")],
                    calls: vec![],
                }),
                t_today + 2_000,
            )?,
        ],
        Some(false),
    );
    let settled_snap = settled.snapshot();
    assert!(
        settled_snap.live_text.is_empty(),
        "initial open_bot ending on terminal Assistant must clear captured live_text"
    );
    assert!(
        settled_snap.live_process.is_none(),
        "initial open_bot ending on terminal Assistant must clear captured live_process"
    );
    Ok(())
}

#[test]
fn reloading_a_bot_tail_preserves_the_oldest_page_and_cursor() -> TestResult {
    let mut thread = BotThreadState::new(sample_bot_detail(BotRunState::Idle), "homie:test".into());
    let message = |id| {
        bot_event(
            id,
            None,
            EventKind::User {
                parts: vec![Part::text("hello")],
            },
            500,
        )
    };
    let recent = [message(10)?, message(11)?];
    thread.ingest_events(&recent, Some(true));
    thread.ingest_events(&[message(1)?], Some(false));
    thread.ingest_events(&recent, Some(true));
    let snapshot = thread.snapshot();
    assert_eq!(snapshot.oldest_event_id, Some(1));
    assert!(!snapshot.has_more_history);
    assert_eq!(snapshot.messages.len(), 3);
    Ok(())
}
