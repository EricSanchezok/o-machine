// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;
use std::sync::Arc;

use om_ext_todo::{
    ArchiveReason, ExportFormat, SetListOutcome, SetTodoInput, SqliteTodoStore, TodoClearRequest,
    TodoExportRequest, TodoHistoryRequest, TodoItemAdd, TodoItemDraft, TodoItemPatch,
    TodoItemStatus, TodoListState, TodoRuntimeConfig, TodoService, TodoStore, UpdateTodoInput,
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

    let saved = service
        .set_list(
            &bot,
            SetTodoInput {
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
        )
        .await?;
    assert!(matches!(saved, SetListOutcome::Saved(ref l) if l.revision == 1));

    // Step 1 finishes with note + refs, Step 2 starts, and Step 3 is inserted after #1.
    let updated = service
        .update_list(
            &bot,
            UpdateTodoInput {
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
                add: vec![TodoItemAdd {
                    title: "Verify auth middleware".to_owned(),
                    after_id: Some(1),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                }],
            },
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
            UpdateTodoInput {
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
            UpdateTodoInput {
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
        )
        .await?;
    assert!(updated3.goal.is_none());
    assert!(updated3.items[0].note.is_none());
    assert!(updated3.items[0].refs.is_empty());

    service.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn lifecycle_pauses_unfinished_archives_completed_and_reaps_closed_bots() -> TestResult {
    let (service, _dir) = build_service().await?;
    let bot = BotId::new("bot-lifecycle")?;

    service
        .set_list(
            &bot,
            SetTodoInput {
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
        )
        .await?;

    // Turn ends while unfinished -> state becomes Paused, item #1 stays InProgress.
    service.on_bot_turn_ended(&bot).await;
    // Duplicate Idle signal is idempotent.
    service.on_bot_status_changed(&bot, BotStatus::Idle).await;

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
            UpdateTodoInput {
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
        )
        .await?;
    assert_eq!(finished.state, TodoListState::Completed);
    assert!(service.render_bot_awareness(&bot, 4_096).is_some());

    // Turn finishes -> Completed list auto-archives and disappears from awareness.
    service.on_bot_turn_ended(&bot).await;
    assert!(service.render_bot_awareness(&bot, 4_096).is_none());

    let hist = service
        .list_history(&TodoHistoryRequest {
            bot_id: Some(bot.clone()),
            reason: Some(ArchiveReason::Completed),
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(hist.archives.len(), 1);
    assert_eq!(hist.archives[0].items.len(), 2);

    // Create another list and close the Bot -> reaped with BotClosed.
    service
        .set_list(
            &bot,
            SetTodoInput {
                goal: Some("Second task".to_owned()),
                items: vec![TodoItemDraft {
                    title: "Halfway".to_owned(),
                    status: TodoItemStatus::InProgress,
                    note: None,
                    refs: Vec::new(),
                }],
            },
        )
        .await?;
    service.on_bot_status_changed(&bot, BotStatus::Closed).await;
    assert!(service.render_bot_awareness(&bot, 4_096).is_none());

    let closed_hist = service
        .list_history(&TodoHistoryRequest {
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
async fn actionable_errors_hot_config_and_control_clear_export_work() -> TestResult {
    let (service, _dir) = build_service().await?;
    let bot = BotId::new("bot-err")?;

    // Updating without an active list gives actionable guidance naming ext_todo_todo__set.
    let missing_err = service
        .update_list(
            &bot,
            UpdateTodoInput {
                goal: Some("x".to_owned()),
                updates: Vec::new(),
                add: Vec::new(),
            },
        )
        .await
        .err()
        .ok_or("expected not_found error")?;
    assert_eq!(missing_err.code(), "not_found");
    assert!(missing_err.to_string().contains("ext_todo_todo__set"));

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
        .set_list(
            &bot,
            SetTodoInput {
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
        )
        .await;
    assert!(too_many.is_err());

    service
        .set_list(
            &bot,
            SetTodoInput {
                goal: Some("Small".to_owned()),
                items: vec![TodoItemDraft {
                    title: "Only".to_owned(),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                }],
            },
        )
        .await?;

    // Unknown ID error lists valid IDs.
    let bad_id = service
        .update_list(
            &bot,
            UpdateTodoInput {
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
        )
        .await
        .err()
        .ok_or("expected unknown id error")?;
    assert!(bad_id.to_string().contains("#1"));

    // Export + operator clear.
    let exported = service
        .export(&TodoExportRequest {
            bot_id: Some(bot.clone()),
            include_history: true,
            format: ExportFormat::Markdown,
        })
        .await?;
    assert_eq!(exported.live_count, 1);
    assert!(exported.content.contains("Only"));

    let cleared = service
        .clear_live(&TodoClearRequest {
            bot_id: bot.clone(),
        })
        .await?;
    assert!(cleared.cleared);
    assert!(cleared.archive_id.is_some());

    let cleared_again = service
        .clear_live(&TodoClearRequest { bot_id: bot })
        .await?;
    assert!(!cleared_again.cleared);

    service.shutdown().await;
    Ok(())
}
