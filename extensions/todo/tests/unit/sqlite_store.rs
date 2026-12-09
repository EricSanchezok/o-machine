// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use om_ext_todo::{
    ArchiveReason, SqliteTodoStore, TodoHistoryRequest, TodoItem, TodoItemStatus, TodoList,
    TodoListRequest, TodoListState, TodoStore as _,
};
use proto::BotId;
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn make_list(bot: &str, goal: &str, ts_ms: i64) -> Result<TodoList, Box<dyn Error>> {
    Ok(TodoList {
        bot_id: BotId::new(bot)?,
        goal: Some(goal.to_owned()),
        revision: 0,
        state: TodoListState::Active,
        next_item_id: 2,
        items: vec![TodoItem {
            id: 1,
            title: "First step".to_owned(),
            status: TodoItemStatus::InProgress,
            note: Some("Started".to_owned()),
            refs: vec!["blob:b_1".to_owned()],
            updated_at_ms: ts_ms,
        }],
        created_at_ms: ts_ms,
        updated_at_ms: ts_ms,
    })
}

#[tokio::test]
async fn sqlite_store_crud_monotonic_revisions_and_archival_roundtrip() -> TestResult {
    let dir = tempdir()?;
    let db_path = dir.path().join("todo.db");
    let store = SqliteTodoStore::open(&db_path).await?;

    let bot_a = BotId::new("bot-a")?;
    let bot_b = BotId::new("bot-b")?;

    // 1. Replace creates rev=1 with no prior archive.
    let saved1 = store
        .replace_live(make_list("bot-a", "Task 1", 1000)?, 1000)
        .await?;
    assert_eq!(saved1.list.revision, 1);
    assert!(saved1.archived_previous.is_none());

    // 2. Update advances revision to rev=2.
    let mut updated_list = saved1.list.clone();
    updated_list.items[0].status = TodoItemStatus::Done;
    updated_list.state = TodoListState::Completed;
    updated_list.updated_at_ms = 2000;
    let saved2 = store.update_live(updated_list).await?;
    assert_eq!(saved2.revision, 2);

    // 3. Replacing archives rev=2 with Replaced and assigns rev=3.
    let saved3 = store
        .replace_live(make_list("bot-a", "Task 2", 3000)?, 3000)
        .await?;
    assert_eq!(saved3.list.revision, 3);
    let prev = saved3
        .archived_previous
        .ok_or("expected archived predecessor")?;
    assert_eq!(prev.revision, 2);
    assert_eq!(prev.reason, ArchiveReason::Replaced);

    // 4. Transition Active -> Paused preserves revision and updates state.
    let paused = store
        .transition_live_state(&bot_a, TodoListState::Active, TodoListState::Paused, 4000)
        .await?
        .ok_or("expected paused list")?;
    assert_eq!(paused.state, TodoListState::Paused);
    assert_eq!(paused.revision, 3);

    // 5. Archiving clears live list; next list starts at rev=4 (monotonic across clear!).
    let cleared = store
        .archive_and_delete_live(&bot_a, ArchiveReason::Cleared, 5000)
        .await?;
    assert!(cleared.archived.is_some());
    assert!(store.get_live(&bot_a).await?.is_none());

    let saved4 = store
        .replace_live(make_list("bot-a", "Task 3", 6000)?, 6000)
        .await?;
    assert_eq!(saved4.list.revision, 4);

    // 6. Second bot + pagination + counts + pruning.
    store
        .replace_live(make_list("bot-b", "Other", 7000)?, 7000)
        .await?;
    let page1 = store
        .list_live(&TodoListRequest {
            state: None,
            bot_id: None,
            limit: Some(1),
            cursor: None,
        })
        .await?;
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].bot_id, bot_b);
    let cursor = page1.next_cursor.ok_or("expected next cursor")?;
    let page2 = store
        .list_live(&TodoListRequest {
            state: None,
            bot_id: None,
            limit: Some(1),
            cursor: Some(cursor),
        })
        .await?;
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].bot_id, bot_a);
    assert!(page2.next_cursor.is_none());

    let counts = store.counts().await?;
    assert_eq!(counts.active, 2);
    assert_eq!(counts.archived, 2);

    let history = store
        .list_history(&TodoHistoryRequest {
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
        .replace_live(make_list("bot-a", "After restart", 8000)?, 8000)
        .await?;
    assert_eq!(saved5.list.revision, 5);
    reopened.close().await?;
    Ok(())
}
