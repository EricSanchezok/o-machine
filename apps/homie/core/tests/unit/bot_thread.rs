// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_homie_core::contract::{BotSenderKind, BotToolStatus, ChatMessageRole, ChatPart};
use o_machine_homie_core::runtime::{
    parse_profile_json, project_bot_timeline, strip_bot_attribution,
};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, Event, EventKind, EventStream, Part, ReasoningBlock, Source};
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

#[test]
fn project_bot_timeline_folds_multi_step_tools_and_reasoning() -> TestResult {
    let op_source = Source::new(SourceId::new("control:homie")?, "control");
    let events = vec![
        bot_event(
            1,
            Some(op_source),
            EventKind::User {
                parts: vec![Part::text(
                    "[source: control:homie (control)]\n检查 Cargo.toml",
                )],
            },
            1_000,
        )?,
        bot_event(
            2,
            None,
            EventKind::Assistant(AssistantTurn {
                parts: vec![],
                reasoning: vec![ReasoningBlock {
                    text: Some("先读取配置文件".to_owned()),
                    signature: None,
                }],
                calls: vec![CapabilityCall {
                    call_id: "c1".to_owned(),
                    name: "workspace_read".to_owned(),
                    args: json!({ "path": "Cargo.toml" }),
                    args_parse_error: None,
                }],
            }),
            1_100,
        )?,
        bot_event(
            3,
            None,
            EventKind::CapabilityResult {
                call_id: "c1".to_owned(),
                parts: vec![Part::text("[workspace]\nmembers = []")],
                is_error: false,
            },
            1_150,
        )?,
        bot_event(
            4,
            None,
            EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("配置文件正常。")],
                reasoning: vec![ReasoningBlock {
                    text: Some("没有语法问题".to_owned()),
                    signature: None,
                }],
                calls: vec![],
            }),
            1_200,
        )?,
    ];

    let msgs = project_bot_timeline(&events, |_| None);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, ChatMessageRole::User);
    assert_eq!(msgs[0].sender, BotSenderKind::Operator);
    assert_eq!(
        msgs[0].parts,
        vec![ChatPart::Text {
            text: "检查 Cargo.toml".to_owned()
        }]
    );

    assert_eq!(msgs[1].role, ChatMessageRole::Assistant);
    let trace = msgs[1].trace.as_ref().ok_or("expected folded trace")?;
    assert_eq!(trace.thinking_text, "先读取配置文件\n\n没有语法问题");
    assert_eq!(trace.steps.len(), 1);
    assert_eq!(trace.steps[0].name, "workspace_read");
    assert_eq!(trace.steps[0].args_summary, "Cargo.toml");
    assert_eq!(trace.steps[0].status, BotToolStatus::Ok);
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

    let msgs = project_bot_timeline(&events, |_| None);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].sender, BotSenderKind::Foreground);
    assert_eq!(msgs[1].role, ChatMessageRole::Assistant);
    assert!(msgs[1].parts.is_empty());
    let trace = msgs[1]
        .trace
        .as_ref()
        .ok_or("expected trailing orphan trace")?;
    assert_eq!(trace.steps.len(), 1);
    assert_eq!(trace.steps[0].name, "talk");
    assert_eq!(trace.steps[0].status, BotToolStatus::Error);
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
