// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::time::Duration;

use om_ext_todo::{
    SIGNAL_LIST_CHANGED, TodoChangeKind, TodoControlClient as _, TodoItemDraft, TodoItemPatch,
    TodoItemStatus, TodoListChangedSignal, TodoListRequest, TodoSetRequest, TodoUpdateRequest,
};
use proto::control::{BotSpawnRequest, BotTalkRequest};
use proto::event::{Part, Priority};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::wire::SignalServerFrame;
use tempfile::tempdir;

use crate::TestResult;
use crate::harness::{ScriptedStep, TodoHarness};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn control_plane_writes_cas_batch_list_and_typed_blocked_signal() -> TestResult {
    let dir = tempdir()?;
    let h = TodoHarness::start(dir.path(), 100_000).await?;

    let mut sig_conn = h
        .admin
        .connect_signals(
            SignalFilter::topics([SignalTopic::Custom]).with_custom_patterns(["todo.*"]),
        )
        .await?;

    // Spawn two idle Bots so we can exercise Control Plane seeding, CAS, and batch queries.
    h.oracle.push_step(ScriptedStep::finish());
    let bot_one = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "ops-one".to_owned(),
            role: "Ops specialist one".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("ready")]),
        })
        .await?;
    h.wait_bot_idle(&bot_one.id).await?;

    h.oracle.push_step(ScriptedStep::finish());
    let bot_two = h
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "ops-two".to_owned(),
            role: "Ops specialist two".to_owned(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: Some(vec![Part::text("ready")]),
        })
        .await?;
    h.wait_bot_idle(&bot_two.id).await?;
    let _ = h.oracle.take_recorded();

    // 1. Operator seeds Bot One via `todo.set` with CAS expected_revision = 0.
    let seeded = h
        .admin
        .todo_set(&TodoSetRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(0),
            goal: Some("Deploy release v2".to_owned()),
            items: vec![
                TodoItemDraft {
                    title: "Run smoke checks".to_owned(),
                    status: TodoItemStatus::InProgress,
                    note: None,
                    refs: Vec::new(),
                },
                TodoItemDraft {
                    title: "Promote traffic".to_owned(),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                },
            ],
        })
        .await?;
    let list_one = seeded.list.ok_or("expected seeded list")?;
    assert_eq!(list_one.revision, 1);
    assert_eq!(list_one.updated_by, "control:cli:admin");

    // Also seed Bot Two (non-blocked) to test `has_blocked` + batch `bot_ids`.
    h.admin
        .todo_set(&TodoSetRequest {
            bot_id: bot_two.id.clone(),
            expected_revision: Some(0),
            goal: Some("Monitor metrics".to_owned()),
            items: vec![TodoItemDraft {
                title: "Check p99 latency".to_owned(),
                status: TodoItemStatus::Pending,
                note: None,
                refs: Vec::new(),
            }],
        })
        .await?;

    // 2. Operator updates Bot One item #1 to `blocked` with valid CAS -> rev=2.
    let updated = h
        .admin
        .todo_update(&TodoUpdateRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(1),
            goal: None,
            updates: vec![TodoItemPatch {
                id: 1,
                status: Some(TodoItemStatus::Blocked),
                title: None,
                note: Some("Awaiting human MFA approval".to_owned()),
                refs: Some(vec!["ticket:OPS-42".to_owned()]),
            }],
            add: Vec::new(),
        })
        .await?;
    assert_eq!(updated.list.revision, 2);
    assert_eq!(updated.list.updated_by, "control:cli:admin");

    // 3. Stale CAS on `todo.update` fails cleanly with conflict.
    let stale_err = h
        .admin
        .todo_update(&TodoUpdateRequest {
            bot_id: bot_one.id.clone(),
            expected_revision: Some(1),
            goal: Some("Stale write".to_owned()),
            updates: Vec::new(),
            add: Vec::new(),
        })
        .await
        .err()
        .ok_or("expected conflict on stale expected_revision")?;
    assert!(
        stale_err
            .to_string()
            .to_ascii_lowercase()
            .contains("conflict")
            || stale_err.to_string().contains("revision"),
        "expected conflict diagnostic, got: {stale_err}"
    );

    // 4. Batch `todo.list` with `bot_ids`, `has_blocked = true`, `include_items = true`.
    let blocked_dashboard = h
        .admin
        .todo_list(&TodoListRequest {
            bot_ids: vec![bot_one.id.clone(), bot_two.id.clone()],
            has_blocked: Some(true),
            include_items: true,
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(blocked_dashboard.lists.len(), 1);
    assert_eq!(blocked_dashboard.lists[0].bot_id, bot_one.id);
    assert_eq!(
        blocked_dashboard.lists[0].items.as_ref().map(Vec::len),
        Some(2)
    );

    // 5. Typed `TodoListChangedSignal` reflects `has_blocked == true`, `changed_item_ids == [1]`,
    //    `updated_by == "control:cli:admin"`, and embedded `list`.
    let mut saw_blocked_signal = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !saw_blocked_signal {
        if let Ok(Some(Ok(SignalServerFrame::Signal {
            signal: Signal::Custom(custom),
            ..
        }))) = tokio::time::timeout(Duration::from_millis(200), sig_conn.recv()).await
            && custom.name == SIGNAL_LIST_CHANGED
        {
            let parsed: TodoListChangedSignal = serde_json::from_value(custom.payload)?;
            if parsed.bot_id == bot_one.id
                && parsed.revision == 2
                && parsed.has_blocked
                && parsed.change_kind == TodoChangeKind::Updated
                && parsed.updated_by == "control:cli:admin"
                && parsed.changed_item_ids == vec![1]
                && parsed.list.is_some()
            {
                saw_blocked_signal = true;
            }
        }
    }
    assert!(
        saw_blocked_signal,
        "expected typed TodoListChangedSignal with has_blocked=true and embedded list"
    );

    // 6. When Bot One wakes up, it sees the operator-seeded & updated <todo_list rev="2"> via BeforeInfer!
    h.oracle.push_step(ScriptedStep::finish());
    h.admin
        .bots()
        .talk(&BotTalkRequest {
            bot_id: bot_one.id.clone(),
            parts: vec![Part::text("check your seeded checklist")],
            priority: Priority::Normal,
            idempotency_key: Some("check-seeded-1".to_owned()),
        })
        .await?;
    h.wait_bot_idle(&bot_one.id).await?;

    let recs = h.oracle.take_recorded();
    assert_eq!(recs.len(), 1);
    let injected = recs[0].user_texts.join("\n");
    assert!(injected.contains("<todo_list rev=\"2\" state=\"active\" progress=\"0/2\">"));
    assert!(injected.contains("Deploy release v2"));
    assert!(injected.contains("Awaiting human MFA approval"));

    h.shutdown().await
}
