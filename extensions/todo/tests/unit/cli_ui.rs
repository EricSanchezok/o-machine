// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use host::theme::ColorMode;
use om_ext_todo::cli::ui::{
    format_bytes, render_clear, render_history, render_list, render_show, render_status,
};
use om_ext_todo::{
    ArchiveReason, TodoArchiveRecord, TodoClearResponse, TodoCounts, TodoHistoryResponse, TodoItem,
    TodoItemStatus, TodoList, TodoListResponse, TodoListState, TodoListSummary, TodoStatusReport,
};
use proto::BotId;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cli_ui_renders_status_list_show_history_and_clear() -> TestResult {
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(4096), "4.0 KiB");
    assert_eq!(format_bytes(2 * 1024 * 1024), "2.00 MiB");

    let status = render_status(
        &TodoStatusReport {
            counts: TodoCounts {
                active: 2,
                paused: 1,
                completed: 0,
                archived: 5,
            },
            max_items: 15,
            max_inject_bytes: 4096,
            archive_retention_days: 30,
            config_revision: 2,
            schema_version: 1,
            db_size_bytes: 16_384,
        },
        ColorMode::Plain,
        Some(100),
    );
    assert!(status.contains("2 active"));
    assert!(status.contains("1 paused"));
    assert!(status.contains("5 archived"));
    assert!(status.contains("config rev 2"));

    let bot_id = BotId::new("bot-ui")?;
    let list = TodoList {
        bot_id: bot_id.clone(),
        goal: Some("Build CLI".to_owned()),
        revision: 3,
        state: TodoListState::Paused,
        next_item_id: 3,
        items: vec![
            TodoItem {
                id: 1,
                title: "Design commands".to_owned(),
                status: TodoItemStatus::Done,
                note: Some("Aligned with om-scheduler".to_owned()),
                refs: vec!["src/cli/mod.rs".to_owned()],
                updated_at_ms: 1_700_000_001_000,
            },
            TodoItem {
                id: 2,
                title: "Verify rendering".to_owned(),
                status: TodoItemStatus::InProgress,
                note: None,
                refs: Vec::new(),
                updated_at_ms: 1_700_000_002_000,
            },
        ],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_002_000,
    };

    let list_view = render_list(
        &TodoListResponse {
            lists: vec![TodoListSummary::from(&list)],
            next_cursor: None,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(list_view.contains("bot-ui"));
    assert!(list_view.contains("paused"));
    assert!(list_view.contains("Verify rendering"));

    let show_view = render_show("bot-ui", Some(&list), ColorMode::Plain, Some(100));
    assert!(show_view.contains("Build CLI"));
    assert!(show_view.contains("Aligned with om-scheduler"));
    assert!(show_view.contains("src/cli/mod.rs"));

    let empty_show = render_show("bot-none", None, ColorMode::Plain, Some(100));
    assert!(empty_show.contains("No live todo list"));

    let hist_view = render_history(
        &TodoHistoryResponse {
            archives: vec![TodoArchiveRecord {
                archive_id: "tda_aaaabbbbccccdddd".to_owned(),
                bot_id: bot_id.clone(),
                reason: ArchiveReason::Completed,
                goal: Some("Done task".to_owned()),
                revision: 5,
                items: list.items,
                created_at_ms: 1_700_000_000_000,
                archived_at_ms: 1_700_000_009_000,
            }],
            next_cursor: None,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(hist_view.contains("tda_aaaabbbbccccdddd"));
    assert!(hist_view.contains("completed"));

    let cleared = render_clear(
        &TodoClearResponse {
            bot_id,
            cleared: true,
            archive_id: Some("tda_1111222233334444".to_owned()),
        },
        ColorMode::Plain,
    );
    assert!(cleared.contains("tda_1111222233334444"));
    Ok(())
}
