// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use om_ext_todo::{
    ArchiveReason, ExportFormat, SIGNAL_LIST_ARCHIVED, SIGNAL_LIST_CHANGED, TODO_CONTROL_INTERFACE,
    TODO_CONTROL_NAMESPACE, TOOL_SET, TOOL_UPDATE, TodoClearRequest, TodoControlClient as _,
    TodoExportRequest, TodoGetRequest, TodoHistoryGetRequest, TodoHistoryListRequest,
    TodoItemStatus, TodoListArchivedSignal, TodoListChangedSignal, TodoListRequest, TodoListState,
};
use proto::ExtensionConfigSnapshot;
use proto::capability::CapabilityCall;
use proto::control::{BotSpawnRequest, BotTalkRequest};
use proto::event::{Part, Priority};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use sdk::ExtensionHandler as _;
use serde_json::json;
use tempfile::tempdir;

use crate::TestResult;
use crate::harness::{ScriptedStep, TodoHarness, wait_until};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn end_to_end_compaction_survival_paused_idle_auto_archive_signals_and_control_rpcs()
-> TestResult {
    let dir = tempdir()?;
    // 1_000 context tokens with 75% watermark -> 800 input_tokens triggers real mid-turn compaction!
    let h = TodoHarness::start(dir.path(), 1_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // Subscribe to custom todo.* signals to verify real-time SignalBus emissions.
    let mut sig_conn = h
        .admin
        .connect_signals(
            SignalFilter::topics([SignalTopic::Custom]).with_custom_patterns(["todo.*"]),
        )
        .await?;

    // Turn 1 (3 steps inside one turn):
    // - Step 1: set(2 items)
    // - Step 2: update(#1 done with note+refs, #2 in_progress) + 800 input_tokens -> triggers mid-turn compaction!
    // - Step 3: post-compaction inference MUST see <todo_list rev="2" ...> re-injected via BeforeInfer, then ends turn unfinished -> Paused (rev=3)!
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c1".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Analyze competitor pricing",
            "items": [
                { "title": "Fetch pricing pages", "status": "in_progress" },
                { "title": "Write comparison summary", "status": "pending" }
            ]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls_with_tokens(
        vec![CapabilityCall {
            call_id: "c2".to_owned(),
            name: wire_update.clone(),
            args: json!({
                "updates": [
                    {
                        "id": 1,
                        "status": "done",
                        "note": "Vendor A is $20/seat; Vendor B is usage-based",
                        "refs": ["/workspace/pricing.csv", "blob:b_price_1"]
                    },
                    {
                        "id": 2,
                        "status": "in_progress"
                    }
                ]
            }),
            args_parse_error: None,
        }],
        800,
    ));
    h.oracle.push_step(ScriptedStep::finish());

    let bot = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "analyst".to_owned(),
            role: "Pricing analyst".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("Analyze competitor pricing")]),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn1_recs = h.oracle.take_recorded();
    assert_eq!(turn1_recs.len(), 3);
    // Step 3 ran right after mid-turn compaction: verify live <todo_list rev="2"> survived compaction!
    let step3_joined = turn1_recs[2].user_texts.join("\n");
    assert!(
        step3_joined.contains("<todo_list rev=\"2\" state=\"active\" progress=\"1/2\">"),
        "expected post-compaction <todo_list rev=2>, got:\n{step3_joined}"
    );
    assert!(step3_joined.contains("Vendor A is $20/seat; Vendor B is usage-based"));
    assert!(step3_joined.contains("blob:b_price_1"));

    // Wait for TurnFinished / Idle signal to transition list to Paused (advancing rev 2 -> 3).
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .ok()
            .and_then(|r| r.list)
            .is_some_and(|l| l.state == TodoListState::Paused)
    })
    .await?;

    let paused_list = h
        .admin
        .todo_get(&TodoGetRequest::new(bot.id.clone()))
        .await?
        .list
        .ok_or("expected paused list")?;
    assert_eq!(paused_list.state, TodoListState::Paused);
    assert_eq!(paused_list.revision, 3);
    assert_eq!(paused_list.items[1].status, TodoItemStatus::InProgress);

    // Control Plane reflection: interface == "todo" with all 10 symmetrical RPCs.
    let services = h.admin.runtime().controls().await?;
    let todo_svc = services
        .iter()
        .find(|s| s.namespace == TODO_CONTROL_NAMESPACE)
        .ok_or("todo control service not registered")?;
    assert_eq!(
        todo_svc.interface,
        Some(proto::InterfaceContract::new(
            TODO_CONTROL_INTERFACE,
            proto::ContractVersion::new(1, 0),
        )?)
    );
    assert_eq!(todo_svc.actions.len(), 10);

    let status_report = h.admin.todo_status().await?;
    assert_eq!(status_report.counts.paused, 1);
    let test_report = h.admin.todo_test_config().await?;
    assert!(test_report.ok);
    assert!(test_report.message.contains("todo.db"));

    // Turn 2: Bot wakes up -> sees <todo_list rev="3" state="paused"> with guidance -> finishes #2 -> TurnFinished auto-archives!
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c3".to_owned(),
        name: wire_update.clone(),
        args: json!({
            "updates": [
                {
                    "id": 2,
                    "status": "done",
                    "note": "Summary written to /workspace/summary.md",
                    "refs": ["/workspace/summary.md"]
                }
            ]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("Please finish step 2")],
            priority: Priority::Normal,
            idempotency_key: Some("resume-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn2_recs = h.oracle.take_recorded();
    assert_eq!(turn2_recs.len(), 2);
    let wake_joined = turn2_recs[0].user_texts.join("\n");
    assert!(wake_joined.contains("state=\"paused\""));
    assert!(wake_joined.contains(&wire_update));

    // Wait for TurnFinished to auto-archive the completed list.
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .is_ok_and(|r| r.list.is_none() && r.last_archive.is_some())
    })
    .await?;

    // `todo.get` seamlessly surfaces `last_archive` for UIs even after live completion archival.
    let post_complete = h
        .admin
        .todo_get(&TodoGetRequest::new(bot.id.clone()))
        .await?;
    assert!(post_complete.list.is_none());
    let last_archive = post_complete
        .last_archive
        .ok_or("expected last_archive on todo.get")?;
    assert_eq!(last_archive.reason, ArchiveReason::Completed);
    assert_eq!(last_archive.items.len(), 2);

    // Point lookup via `todo.history.get(archive_id)` returns the exact archived snapshot.
    let by_id = h
        .admin
        .todo_history_get(&TodoHistoryGetRequest {
            archive_id: last_archive.archive_id.clone(),
        })
        .await?;
    assert_eq!(by_id.archive, Some(last_archive));

    let history = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot.id.clone()),
            reason: Some(ArchiveReason::Completed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(history.archives.len(), 1);
    assert_eq!(history.archives[0].items.len(), 2);
    assert_eq!(
        history.archives[0].items[0].note.as_deref(),
        Some("Vendor A is $20/seat; Vendor B is usage-based")
    );

    // Turn 3: Bot starts fresh -> receives 0 <todo_list> bytes!
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("quick follow-up")],
            priority: Priority::Normal,
            idempotency_key: Some("clean-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let turn3_recs = h.oracle.take_recorded();
    assert_eq!(turn3_recs.len(), 1);
    assert!(
        !turn3_recs[0]
            .user_texts
            .iter()
            .any(|t| t.contains("<todo_list")),
        "completed list must not leak into subsequent turns"
    );

    // Verify both todo.list.changed and todo.list.archived decode into typed SignalBus DTOs.
    let mut saw_changed_with_list = false;
    let mut saw_archived = false;
    let sig_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < sig_deadline && !(saw_changed_with_list && saw_archived) {
        if let Ok(Some(Ok(SignalServerFrame::Signal {
            signal: Signal::Custom(custom),
            ..
        }))) = tokio::time::timeout(Duration::from_millis(200), sig_conn.recv()).await
        {
            if custom.name == SIGNAL_LIST_CHANGED {
                let parsed: TodoListChangedSignal = serde_json::from_value(custom.payload)?;
                if parsed.bot_id == bot.id && parsed.list.is_some() {
                    saw_changed_with_list = true;
                }
            } else if custom.name == SIGNAL_LIST_ARCHIVED {
                let parsed: TodoListArchivedSignal = serde_json::from_value(custom.payload)?;
                if parsed.bot_id == bot.id && parsed.reason == ArchiveReason::Completed {
                    saw_archived = true;
                }
            }
        }
    }
    assert!(
        saw_changed_with_list,
        "expected typed todo.list.changed signal with embedded list"
    );
    assert!(saw_archived, "expected typed todo.list.archived signal");

    // Verify export (JSON & Markdown) + BotStatus::Closed reaping + hot config reload.
    let export_md = h
        .admin
        .todo_export(&TodoExportRequest {
            bot_id: Some(bot.id.clone()),
            include_history: true,
            format: ExportFormat::Markdown,
        })
        .await?;
    assert_eq!(export_md.live_count, 0);
    assert_eq!(export_md.history_count, 1);
    assert!(!export_md.truncated);
    assert!(export_md.content.contains("Analyze competitor pricing"));

    // Create a list and close the Bot -> reaped as BotClosed.
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "c4".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Before close",
            "items": [{ "title": "In flight", "status": "in_progress" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot.id.clone(),
            parts: vec![Part::text("start second task")],
            priority: Priority::Normal,
            idempotency_key: Some("second-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot.id).await?;

    let live_before_close = h.admin.todo_list(&TodoListRequest::default()).await?;
    assert_eq!(live_before_close.lists.len(), 1);

    h.admin.bots().close(&bot.id).await?;
    wait_until(Duration::from_secs(5), || async {
        h.admin
            .todo_get(&TodoGetRequest::new(bot.id.clone()))
            .await
            .is_ok_and(|r| r.list.is_none())
    })
    .await?;

    let closed_history = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot.id.clone()),
            reason: Some(ArchiveReason::BotClosed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(closed_history.archives.len(), 1);

    // Hot config reload via on_config_changed updates reported config_revision & max_items.
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("max_items".to_owned(), json!(7));
    h.manager
        .on_config_changed(Arc::new(ExtensionConfigSnapshot {
            extension_id: "todo".to_owned(),
            schema_version: 1,
            revision: 9,
            values: vals,
            secrets: std::collections::BTreeMap::new(),
        }))
        .await;
    let reloaded_status = h.admin.todo_status().await?;
    assert_eq!(reloaded_status.config_revision, 9);
    assert_eq!(reloaded_status.max_items, 7);

    // Operator clear on empty bot returns cleared = false cleanly.
    let clear_noop = h
        .admin
        .todo_clear(&TodoClearRequest {
            bot_id: bot.id.clone(),
            expected_revision: None,
        })
        .await?;
    assert!(!clear_noop.cleared);

    h.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn multi_bot_isolation_clear_archival_and_actionable_errors() -> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let wire_set = h.wire_tool(TOOL_SET);
    let wire_update = h.wire_tool(TOOL_UPDATE);

    // Bot A creates a private list and goes idle (Paused).
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "a1".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Bot A secret goal",
            "items": [{ "title": "Private A step", "status": "in_progress" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    let bot_a = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "bot-a".to_owned(),
            role: "Specialist A".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("start A")]),
        })
        .await?;
    h.wait_bot_idle(&bot_a.id).await?;
    let _ = h.oracle.take_recorded();

    // Bot B starts without a list, calls `update` (receives actionable error), then clears after creating.
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b1".to_owned(),
        name: wire_update.clone(),
        args: json!({ "goal": "premature update" }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b2".to_owned(),
        name: wire_set.clone(),
        args: json!({
            "goal": "Bot B goal",
            "items": [{ "title": "Private B step", "status": "pending" }]
        }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::calls(vec![CapabilityCall {
        call_id: "b3".to_owned(),
        name: wire_set.clone(),
        args: json!({ "items": [] }),
        args_parse_error: None,
    }]));
    h.oracle.push_step(ScriptedStep::finish());

    let bot_b = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "bot-b".to_owned(),
            role: "Specialist B".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("start B")]),
        })
        .await?;
    h.wait_bot_idle(&bot_b.id).await?;

    let b_recs = h.oracle.take_recorded();
    assert_eq!(b_recs.len(), 4);
    // Bot B must never see Bot A's private todo list in its context.
    for rec in &b_recs {
        assert!(
            !rec.user_texts
                .iter()
                .any(|t| t.contains("Bot A secret goal"))
        );
    }

    // Bot B's cleared list is archived with ArchiveReason::Cleared while Bot A's list stays intact.
    let a_live = h
        .admin
        .todo_get(&TodoGetRequest::new(bot_a.id.clone()))
        .await?;
    assert!(a_live.list.is_some());

    let b_live = h
        .admin
        .todo_get(&TodoGetRequest::new(bot_b.id.clone()))
        .await?;
    assert!(b_live.list.is_none());

    let b_hist = h
        .admin
        .todo_history_list(&TodoHistoryListRequest {
            bot_id: Some(bot_b.id.clone()),
            reason: Some(ArchiveReason::Cleared),
            limit: Some(5),
            cursor: None,
        })
        .await?;
    assert_eq!(b_hist.archives.len(), 1);

    h.shutdown().await
}
