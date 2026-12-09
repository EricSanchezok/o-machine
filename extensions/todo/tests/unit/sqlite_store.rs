// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use om_ext_todo::{
    ArchiveReason, SqliteTodoStore, TodoHistoryListRequest, TodoItem, TodoItemStatus, TodoList,
    TodoListRequest, TodoListState, TodoStore as _,
};
use proto::BotId;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn make_list(
    bot: &str,
    goal: &str,
    status: TodoItemStatus,
    ts_ms: i64,
) -> Result<TodoList, Box<dyn Error>> {
    Ok(TodoList {
        bot_id: BotId::new(bot)?,
        goal: Some(goal.to_owned()),
        revision: 0,
        state: TodoListState::Active,
        updated_by: format!("bot:{bot}"),
        next_item_id: 2,
        items: vec![TodoItem {
            id: 1,
            title: "First step".to_owned(),
            status,
            note: Some("Started".to_owned()),
            refs: vec!["blob:b_1".to_owned()],
            updated_at_ms: ts_ms,
        }],
        created_at_ms: ts_ms,
        updated_at_ms: ts_ms,
    })
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sqlite_store_crud_cas_filters_and_archival_roundtrip() -> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("todo.db");
    let store = SqliteTodoStore::open(&db_path).await?;

    let bot_a = BotId::new("bot-a")?;
    let bot_b = BotId::new("bot-b")?;
    let bot_c = BotId::new("bot-c")?;

    // 1. Replace with expected_revision = Some(0) succeeds when absent -> rev=1.
    let saved1 = store
        .replace_live(
            make_list("bot-a", "Task 1", TodoItemStatus::InProgress, 1000)?,
            Some(0),
            1000,
        )
        .await?;
    assert_eq!(saved1.list.revision, 1);
    assert!(saved1.archived_previous.is_none());

    // CAS failure when expecting absent (0) or stale revision on replace_live.
    let cas_err = store
        .replace_live(
            make_list("bot-a", "Stale", TodoItemStatus::Pending, 1500)?,
            Some(0),
            1500,
        )
        .await
        .err()
        .ok_or("expected conflict")?;
    assert_eq!(cas_err.code(), "conflict");

    // 2. Update with wrong CAS fails; with exact CAS rev=1 advances to rev=2.
    let mut updated_list = saved1.list.clone();
    updated_list.items[0].status = TodoItemStatus::Done;
    updated_list.state = TodoListState::Completed;
    updated_list.updated_by = "control:cli:admin".to_owned();
    updated_list.updated_at_ms = 2000;
    assert_eq!(
        store
            .update_live(updated_list.clone(), Some(99))
            .await
            .err()
            .ok_or("expected conflict on update_live")?
            .code(),
        "conflict"
    );
    let saved2 = store.update_live(updated_list, Some(1)).await?;
    assert_eq!(saved2.revision, 2);
    assert_eq!(saved2.updated_by, "control:cli:admin");

    // 3. Replacing with expected_revision = Some(2) archives rev=2 with Replaced and assigns rev=3.
    let saved3 = store
        .replace_live(
            make_list("bot-a", "Task 2", TodoItemStatus::Blocked, 3000)?,
            Some(2),
            3000,
        )
        .await?;
    assert_eq!(saved3.list.revision, 3);
    let prev = saved3
        .archived_previous
        .ok_or("expected archived predecessor")?;
    assert_eq!(prev.revision, 2);
    assert_eq!(prev.reason, ArchiveReason::Replaced);
    assert_eq!(prev.updated_by, "bot:bot-a");

    // Point lookup via get_history + get_latest_history.
    let fetched = store
        .get_history(&prev.archive_id)
        .await?
        .ok_or("expected archive by id")?;
    assert_eq!(fetched.archive_id, prev.archive_id);
    assert_eq!(
        store
            .get_latest_history(&bot_a)
            .await?
            .map(|r| r.archive_id),
        Some(prev.archive_id.clone())
    );

    // 4. Transition Active -> Paused advances monotonic revision and updates state + updated_by.
    let paused = store
        .transition_live_state(
            &bot_a,
            TodoListState::Active,
            TodoListState::Paused,
            "system:lifecycle",
            4000,
        )
        .await?
        .ok_or("expected paused list")?;
    assert_eq!(paused.state, TodoListState::Paused);
    assert_eq!(paused.revision, 4);
    assert_eq!(paused.updated_by, "system:lifecycle");

    // 5. Archiving respects CAS and clears live list; next list starts at rev=5 (monotonic!).
    assert_eq!(
        store
            .archive_and_delete_live(&bot_a, ArchiveReason::Cleared, "bot:bot-a", Some(3), 5000)
            .await
            .err()
            .ok_or("expected CAS conflict on archive")?
            .code(),
        "conflict"
    );
    let cleared = store
        .archive_and_delete_live(&bot_a, ArchiveReason::Cleared, "bot:bot-a", Some(4), 5000)
        .await?;
    assert!(cleared.is_some());
    assert!(store.get_live(&bot_a).await?.is_none());

    let saved4 = store
        .replace_live(
            make_list("bot-a", "Task 3", TodoItemStatus::Blocked, 6000)?,
            None,
            6000,
        )
        .await?;
    assert_eq!(saved4.list.revision, 5);

    // 6. Multi-bot batch `bot_ids`, `has_blocked`, pagination, counts, and pruning.
    store
        .replace_live(
            make_list("bot-b", "Other", TodoItemStatus::InProgress, 7000)?,
            None,
            7000,
        )
        .await?;
    store
        .replace_live(
            make_list("bot-c", "Third", TodoItemStatus::Pending, 8000)?,
            None,
            8000,
        )
        .await?;

    let blocked_only = store
        .list_live(&TodoListRequest {
            has_blocked: Some(true),
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(blocked_only.items.len(), 1);
    assert_eq!(blocked_only.items[0].bot_id, bot_a);

    let batch_ab = store
        .list_live(&TodoListRequest {
            bot_ids: vec![bot_a.clone(), bot_b.clone()],
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(batch_ab.items.len(), 2);
    assert_eq!(batch_ab.items[0].bot_id, bot_b);
    assert_eq!(batch_ab.items[1].bot_id, bot_a);

    let page1 = store
        .list_live(&TodoListRequest {
            limit: Some(1),
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].bot_id, bot_c);
    let cursor = page1.next_cursor.ok_or("expected next cursor")?;
    let page2 = store
        .list_live(&TodoListRequest {
            limit: Some(1),
            cursor: Some(cursor),
            ..TodoListRequest::default()
        })
        .await?;
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].bot_id, bot_b);

    let counts = store.counts().await?;
    assert_eq!(counts.active, 3);
    assert_eq!(counts.archived, 2);

    let history = store
        .list_history(&TodoHistoryListRequest {
            bot_id: Some(bot_a.clone()),
            reason: None,
            limit: Some(10),
            cursor: None,
        })
        .await?;
    assert_eq!(history.items.len(), 2);

    let pruned = store.prune_history_before(4000).await?;
    assert_eq!(pruned, 1);

    let diag = store.diagnostics().await?;
    assert_eq!(diag.schema_version, 1);
    assert!(diag.db_size_bytes > 0);

    store.close().await?;

    // 7. Re-opening preserves monotonic bot_revisions across restarts.
    let reopened = SqliteTodoStore::open(&db_path).await?;
    let saved5 = reopened
        .replace_live(
            make_list("bot-a", "After restart", TodoItemStatus::Pending, 9000)?,
            None,
            9000,
        )
        .await?;
    assert_eq!(saved5.list.revision, 6);
    reopened.close().await?;
    Ok(())
}
