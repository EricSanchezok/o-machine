// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;
use std::sync::Arc;

use om_ext_todo::{
    ArchiveReason, ExportFormat, MAX_SIGNAL_EMBEDDED_LIST_BYTES, SqliteTodoStore, TodoChangeKind,
    TodoClearRequest, TodoExportRequest, TodoGetRequest, TodoHistoryGetRequest,
    TodoHistoryListRequest, TodoItem, TodoItemDraft, TodoItemInsertion, TodoItemPatch,
    TodoItemStatus, TodoList, TodoListRequest, TodoListState, TodoRuntimeConfig, TodoService,
    TodoSetInput, TodoSetOutcome, TodoSetRequest, TodoStore, TodoUpdateInput, TodoUpdateRequest,
    build_changed_signal,
};
use proto::store::BotStatus;
use proto::{BotId, ExtensionConfigSnapshot, SourceId};
use sdk::{ClientConfig, OMachineClient};
use serde_json::json;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

async fn build_service() -> Result<(Arc<TodoService>, tempfile::TempDir), Box<dyn Error>> {
    let dir = tempdir()?;
    let store = Arc::new(SqliteTodoStore::open(dir.path().join("todo.db")).await?);
    let client = OMachineClient::new(ClientConfig::new("http://127.0.0.1:1", "unused-token"))?;
    let service = TodoService::spawn(
        store as Arc<dyn TodoStore>,
        client,
        SourceId::new("ext:todo")?,
        TodoRuntimeConfig::default(),
    )
    .await?;
    Ok((service, dir))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn update_preserves_omitted_fields_and_clears_explicit_empty_values() -> TestResult {
    let (service, _dir) = build_service().await?;
    let bot = BotId::new("bot-worker")?;
    let actor = "bot:bot-worker";

    let saved = service
        .set_list(
            &bot,
            TodoSetInput {
                goal: Some("Audit API".to_owned()),
                items: vec![
                    TodoItemDraft {
                        title: "Inspect endpoints".to_owned(),
                        status: TodoItemStatus::InProgress,
                        note: None,
                        refs: Vec::new(),
                    },
                    TodoItemDraft {
                        title: "Write report".to_owned(),
                        status: TodoItemStatus::Pending,
                        note: None,
                        refs: Vec::new(),
                    },
                ],
            },
            actor,
            None,
        )
        .await?;
    assert!(matches!(saved, TodoSetOutcome::Saved { ref list, .. } if list.revision == 1));

    // Step 1 finishes with note + refs, Step 2 starts, and Step 3 is inserted after #1.
    let updated = service
        .update_list(
            &bot,
            TodoUpdateInput {
                goal: None,
                updates: vec![
                    TodoItemPatch {
                        id: 1,
                        status: Some(TodoItemStatus::Done),
                        title: None,
                        note: Some("Found 3 unauthenticated routes".to_owned()),
                        refs: Some(vec![
                            "/workspace/audit.md".to_owned(),
                            "blob:b_77".to_owned(),
                        ]),
                    },
                    TodoItemPatch {
                        id: 2,
                        status: Some(TodoItemStatus::InProgress),
                        title: None,
                        note: None,
                        refs: None,
                    },
                ],
                add: vec![TodoItemInsertion {
                    title: "Verify auth middleware".to_owned(),
                    after_id: Some(1),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                }],
            },
            actor,
            Some(1),
        )
        .await?;

    assert_eq!(updated.revision, 2);
    assert_eq!(updated.items.len(), 3);
    assert_eq!(updated.items[0].id, 1);
    assert_eq!(updated.items[1].id, 3);
    assert_eq!(updated.items[2].id, 2);

    // Updating #2 without mentioning #1 or omitting #1's note/refs keeps them intact.
    let updated2 = service
        .update_list(
            &bot,
            TodoUpdateInput {
                goal: None,
                updates: vec![
                    TodoItemPatch {
                        id: 1,
                        status: None,
                        title: Some("Inspect REST endpoints".to_owned()),
                        note: None,
                        refs: None,
                    },
                    TodoItemPatch {
                        id: 2,
                        status: Some(TodoItemStatus::Blocked),
                        title: None,
                        note: Some("Waiting for staging creds".to_owned()),
                        refs: None,
                    },
                ],
                add: Vec::new(),
            },
            actor,
            Some(2),
        )
        .await?;

    assert_eq!(updated2.items[0].title, "Inspect REST endpoints");
    assert_eq!(
        updated2.items[0].note.as_deref(),
        Some("Found 3 unauthenticated routes")
    );
    assert_eq!(
        updated2.items[0].refs,
        vec!["/workspace/audit.md", "blob:b_77"]
    );

    // Explicit "" clears note/goal and [] clears refs.
    let updated3 = service
        .update_list(
            &bot,
            TodoUpdateInput {
                goal: Some(String::new()),
                updates: vec![TodoItemPatch {
                    id: 1,
                    status: None,
                    title: None,
                    note: Some(String::new()),
                    refs: Some(Vec::new()),
                }],
                add: Vec::new(),
            },
            actor,
            None,
        )
        .await?;
    assert!(updated3.goal.is_none());
    assert!(updated3.items[0].note.is_none());
    assert_eq!(updated3.items[0].refs, Vec::<String>::new());

    service.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn lifecycle_pauses_unfinished_archives_completed_and_exposes_last_archive() -> TestResult {
    let (service, _dir) = build_service().await?;
    let bot = BotId::new("bot-lifecycle")?;
    let actor = "bot:bot-lifecycle";

    service
        .set_list(
            &bot,
            TodoSetInput {
                goal: Some("Long task".to_owned()),
                items: vec![
                    TodoItemDraft {
                        title: "Step A".to_owned(),
                        status: TodoItemStatus::InProgress,
                        note: None,
                        refs: Vec::new(),
                    },
                    TodoItemDraft {
                        title: "Step B".to_owned(),
                        status: TodoItemStatus::Pending,
                        note: None,
                        refs: Vec::new(),
                    },
                ],
            },
            actor,
            None,
        )
        .await?;

    // Turn ends while unfinished -> state becomes Paused (bumping rev), item #1 stays InProgress.
    service.on_bot_turn_ended(&bot).await;
    // Duplicate Idle signal is idempotent.
    service.on_bot_status_changed(&bot, BotStatus::Idle).await;

    let paused_live = service
        .get_live(&TodoGetRequest::new(bot.clone()))
        .await?
        .list
        .ok_or("expected paused list")?;
    assert_eq!(paused_live.state, TodoListState::Paused);
    assert_eq!(paused_live.revision, 2);

    // Control Plane update on a Paused list with unfinished items preserves Paused state.
    let ctrl_paused = service
        .control_update(
            TodoUpdateRequest {
                bot_id: bot.clone(),
                expected_revision: Some(2),
                goal: Some("Long task (edited)".to_owned()),
                updates: Vec::new(),
                add: Vec::new(),
            },
            "control:cli:admin",
        )
        .await?;
    assert_eq!(ctrl_paused.list.state, TodoListState::Paused);
    assert_eq!(ctrl_paused.list.revision, 3);

    let awareness = service
        .render_bot_awareness(&bot, 4_096)
        .ok_or("expected paused awareness")?;
    assert!(awareness.contains("state=\"paused\""));
    assert!(awareness.contains("[>] #1 Step A"));
    assert!(awareness.contains("ext_todo_todo__update"));

    // Next turn finishes all items -> state becomes Completed (still visible before turn ends).
    let finished = service
        .update_list(
            &bot,
            TodoUpdateInput {
                goal: None,
                updates: vec![
                    TodoItemPatch {
                        id: 1,
                        status: Some(TodoItemStatus::Done),
                        title: None,
                        note: Some("A complete".to_owned()),
                        refs: None,
                    },
                    TodoItemPatch {
                        id: 2,
                        status: Some(TodoItemStatus::Skipped),
                        title: None,
                        note: Some("Not needed".to_owned()),
                        refs: None,
                    },
                ],
                add: Vec::new(),
            },
            actor,
            None,
        )
        .await?;
    assert_eq!(finished.state, TodoListState::Completed);
    assert!(service.render_bot_awareness(&bot, 4_096).is_some());

    // Turn finishes -> Completed list auto-archives and disappears from awareness.
    service.on_bot_turn_ended(&bot).await;
    assert!(service.render_bot_awareness(&bot, 4_096).is_none());

    // `todo.get` with `include_last_archive = true` (default) surfaces the just-archived run.
    let get_with_fallback = service.get_live(&TodoGetRequest::new(bot.clone())).await?;
    assert!(get_with_fallback.list.is_none());
    let last_archive = get_with_fallback
        .last_archive
        .ok_or("expected last_archive fallback")?;
    assert_eq!(last_archive.reason, ArchiveReason::Completed);
    assert_eq!(last_archive.items.len(), 2);

    // `todo.get` with `include_last_archive = false` omits `last_archive`.
    let get_without = service
        .get_live(&TodoGetRequest {
            bot_id: bot.clone(),
            include_last_archive: false,
        })
        .await?;
    assert!(get_without.last_archive.is_none());

    // `todo.history.get` fetches the exact snapshot by ID.
    let by_id = service
        .get_history(&TodoHistoryGetRequest {
            archive_id: last_archive.archive_id.clone(),
        })
        .await?;
    assert_eq!(by_id.archive, Some(last_archive));

    // Create another list and close the Bot -> reaped with BotClosed.
    service
        .set_list(
            &bot,
            TodoSetInput {
                goal: Some("Second task".to_owned()),
                items: vec![TodoItemDraft {
                    title: "Halfway".to_owned(),
                    status: TodoItemStatus::InProgress,
                    note: None,
                    refs: Vec::new(),
                }],
            },
            actor,
            None,
        )
        .await?;
    service.on_bot_status_changed(&bot, BotStatus::Closed).await;
    assert!(service.render_bot_awareness(&bot, 4_096).is_none());
    assert_eq!(
        service.tracked_lock_count(),
        0,
        "closing a Bot must evict its per-Bot mutex without leaking memory"
    );

    let closed_hist = service
        .list_history(&TodoHistoryListRequest {
            bot_id: Some(bot.clone()),
            reason: Some(ArchiveReason::BotClosed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(closed_hist.archives.len(), 1);

    service.shutdown().await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn control_writes_cas_errors_hot_config_and_export_work() -> TestResult {
    let (service, _dir) = build_service().await?;
    let bot = BotId::new("bot-err")?;

    // Updating without an active list gives actionable guidance naming `ext_todo_todo__set` for Bots
    // and `todo.set` for Control Plane callers.
    let missing_err = service
        .update_list(
            &bot,
            TodoUpdateInput {
                goal: Some("x".to_owned()),
                updates: Vec::new(),
                add: Vec::new(),
            },
            "bot:bot-err",
            None,
        )
        .await
        .err()
        .ok_or("expected not_found error")?;
    assert_eq!(missing_err.code(), "not_found");
    assert!(missing_err.to_string().contains("ext_todo_todo__set"));

    let ctrl_missing_err = service
        .control_update(
            TodoUpdateRequest {
                bot_id: bot.clone(),
                expected_revision: None,
                goal: Some("x".to_owned()),
                updates: Vec::new(),
                add: Vec::new(),
            },
            "control:cli:admin",
        )
        .await
        .err()
        .ok_or("expected control not_found error")?;
    assert_eq!(ctrl_missing_err.code(), "not_found");
    assert!(ctrl_missing_err.to_string().contains("todo.set"));
    assert!(!ctrl_missing_err.to_string().contains("ext_todo_todo__set"));

    // `test_config` returns host-expected `message` field.
    let test_report = service.test_config(&json!({})).await?;
    assert!(test_report.ok);
    assert!(test_report.message.contains("todo.db"));

    // Hot config lowers max_items to 2 and takes effect immediately.
    let mut values = std::collections::BTreeMap::new();
    values.insert("max_items".to_owned(), json!(2));
    service.apply_config_snapshot(&ExtensionConfigSnapshot {
        extension_id: "todo".to_owned(),
        schema_version: 1,
        revision: 1,
        values,
        secrets: std::collections::BTreeMap::new(),
    });

    let too_many = service
        .control_set(
            TodoSetRequest {
                bot_id: bot.clone(),
                expected_revision: Some(0),
                goal: None,
                items: vec![
                    TodoItemDraft {
                        title: "1".to_owned(),
                        status: TodoItemStatus::Pending,
                        note: None,
                        refs: Vec::new(),
                    },
                    TodoItemDraft {
                        title: "2".to_owned(),
                        status: TodoItemStatus::Pending,
                        note: None,
                        refs: Vec::new(),
                    },
                    TodoItemDraft {
                        title: "3".to_owned(),
                        status: TodoItemStatus::Pending,
                        note: None,
                        refs: Vec::new(),
                    },
                ],
            },
            "control:cli:admin",
        )
        .await
        .err()
        .ok_or("expected too many items error")?;
    assert_eq!(too_many.code(), "invalid_argument");
    assert!(
        !too_many.to_string().contains("max_items"),
        "error must not leak internal config key name: {too_many}"
    );

    let set_resp = service
        .control_set(
            TodoSetRequest {
                bot_id: bot.clone(),
                expected_revision: Some(0),
                goal: Some("Small".to_owned()),
                items: vec![TodoItemDraft {
                    title: "Only".to_owned(),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                }],
            },
            "control:cli:admin",
        )
        .await?;
    let list = set_resp.list.ok_or("expected saved list")?;
    assert_eq!(list.revision, 1);
    assert_eq!(list.updated_by, "control:cli:admin");

    // Stale expected_revision fails with conflict.
    let conflict = service
        .control_update(
            TodoUpdateRequest {
                bot_id: bot.clone(),
                expected_revision: Some(99),
                goal: Some("Stale".to_owned()),
                updates: Vec::new(),
                add: Vec::new(),
            },
            "control:cli:admin",
        )
        .await
        .err()
        .ok_or("expected conflict")?;
    assert_eq!(conflict.code(), "conflict");

    // Unknown ID error lists valid IDs.
    let bad_id = service
        .control_update(
            TodoUpdateRequest {
                bot_id: bot.clone(),
                expected_revision: Some(1),
                goal: None,
                updates: vec![TodoItemPatch {
                    id: 99,
                    status: Some(TodoItemStatus::Done),
                    title: None,
                    note: None,
                    refs: None,
                }],
                add: Vec::new(),
            },
            "control:cli:admin",
        )
        .await
        .err()
        .ok_or("expected unknown id error")?;
    assert!(bad_id.to_string().contains("#1"));

    // List with `include_items: true` embeds items directly.
    let listed = service
        .list_live(&TodoListRequest {
            include_items: true,
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(listed.lists.len(), 1);
    assert_eq!(listed.lists[0].items.as_ref().map(Vec::len), Some(1));

    // Export + operator clear with CAS.
    let exported = service
        .export(&TodoExportRequest {
            bot_id: Some(bot.clone()),
            include_history: true,
            format: ExportFormat::Markdown,
        })
        .await?;
    assert_eq!(exported.live_count, 1);
    assert!(!exported.truncated);
    assert!(exported.content.contains("Only"));

    let cleared = service
        .clear_live(
            &TodoClearRequest {
                bot_id: bot.clone(),
                expected_revision: Some(1),
            },
            "control:cli:admin",
        )
        .await?;
    assert!(cleared.cleared);
    assert!(cleared.archive_id.is_some());

    let cleared_again = service
        .clear_live(
            &TodoClearRequest {
                bot_id: bot,
                expected_revision: None,
            },
            "control:cli:admin",
        )
        .await?;
    assert!(!cleared_again.cleared);

    service.shutdown().await;
    Ok(())
}

#[test]
fn changed_signal_embeds_normal_list_and_drops_oversized_list_under_budget() -> TestResult {
    let bot_id = BotId::new("bot-sig")?;
    let small = TodoList {
        bot_id: bot_id.clone(),
        goal: Some("Signal test".to_owned()),
        revision: 2,
        state: TodoListState::Active,
        updated_by: "bot:bot-sig".to_owned(),
        next_item_id: 3,
        items: vec![TodoItem {
            id: 1,
            title: "Blocked step".to_owned(),
            status: TodoItemStatus::Blocked,
            note: Some("Need OAuth approval".to_owned()),
            refs: Vec::new(),
            updated_at_ms: 1000,
        }],
        created_at_ms: 1000,
        updated_at_ms: 1000,
    };

    let sig = build_changed_signal(&small, TodoChangeKind::Updated, vec![1]);
    assert!(sig.has_blocked);
    assert_eq!(sig.blocked_count, 1);
    assert_eq!(sig.change_kind, TodoChangeKind::Updated);
    assert_eq!(sig.changed_item_ids, vec![1]);
    assert_eq!(sig.list.as_ref(), Some(&small));

    // Construct a synthetic oversized list exceeding 48 KiB: `list` must be omitted cleanly.
    let mut big = small;
    let big_note = "x".repeat(400);
    big.items = (1..=150)
        .map(|id| TodoItem {
            id,
            title: format!("Oversized item #{id}"),
            status: TodoItemStatus::Pending,
            note: Some(big_note.clone()),
            refs: Vec::new(),
            updated_at_ms: 1000,
        })
        .collect();
    assert!(serde_json::to_vec(&big)?.len() > MAX_SIGNAL_EMBEDDED_LIST_BYTES);

    let big_sig = build_changed_signal(&big, TodoChangeKind::Replaced, vec![1]);
    assert!(big_sig.list.is_none());
    assert_eq!(big_sig.total_count, 150);
    Ok(())
}
