// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use host::theme::ColorMode;
use om_ext_todo::cli::ui::{
    format_bytes, render_clear, render_history_list, render_history_show, render_list,
    render_set_result, render_show, render_status, render_update_result, render_watch_archived,
    render_watch_changed,
};
use om_ext_todo::{
    ArchiveReason, TodoArchiveRecord, TodoChangeKind, TodoClearResponse, TodoCounts,
    TodoHistoryListResponse, TodoItem, TodoItemStatus, TodoList, TodoListResponse, TodoListState,
    TodoListSummary, TodoSetResponse, TodoStatusReport, TodoUpdateResponse, build_archived_signal,
    build_changed_signal,
};
use proto::BotId;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
#[allow(clippy::too_many_lines)]
fn cli_ui_renders_all_views_including_last_archive_inline_items_and_watch() -> TestResult {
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
        updated_by: "bot:bot-ui".to_owned(),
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
                status: TodoItemStatus::Blocked,
                note: Some("Waiting on snapshot".to_owned()),
                refs: Vec::new(),
                updated_at_ms: 1_700_000_002_000,
            },
        ],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_002_000,
    };

    let list_view = render_list(
        &TodoListResponse {
            lists: vec![TodoListSummary::from_list(&list, true)],
            next_cursor: None,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(list_view.contains("bot-ui"));
    assert!(list_view.contains("paused"));
    assert!(list_view.contains("1 blocked"));
    assert!(list_view.contains("Design commands"));

    let show_view = render_show("bot-ui", Some(&list), None, ColorMode::Plain, Some(100));
    assert!(show_view.contains("Build CLI"));
    assert!(show_view.contains("bot:bot-ui"));
    assert!(show_view.contains("Aligned with om-scheduler"));
    assert!(show_view.contains("src/cli/mod.rs"));

    let archive = TodoArchiveRecord {
        archive_id: "tda_aaaabbbbccccdddd".to_owned(),
        bot_id: bot_id.clone(),
        reason: ArchiveReason::Completed,
        updated_by: "system:lifecycle".to_owned(),
        goal: Some("Done task".to_owned()),
        revision: 5,
        items: list.items.clone(),
        created_at_ms: 1_700_000_000_000,
        archived_at_ms: 1_700_000_009_000,
    };

    let fallback_show = render_show("bot-ui", None, Some(&archive), ColorMode::Plain, Some(100));
    assert!(fallback_show.contains("most recent archived run"));
    assert!(fallback_show.contains("tda_aaaabbbbccccdddd"));
    assert!(fallback_show.contains("Done task"));

    let empty_show = render_show("bot-none", None, None, ColorMode::Plain, Some(100));
    assert!(empty_show.contains("No live or archived todo list"));

    let hist_view = render_history_list(
        &TodoHistoryListResponse {
            archives: vec![archive.clone()],
            next_cursor: None,
        },
        ColorMode::Plain,
        Some(120),
    );
    assert!(hist_view.contains("tda_aaaabbbbccccdddd"));
    assert!(hist_view.contains("completed"));

    let hist_show = render_history_show(
        &archive.archive_id,
        Some(&archive),
        ColorMode::Plain,
        Some(100),
    );
    assert!(hist_show.contains("Done task"));
    assert!(hist_show.contains("system:lifecycle"));

    let set_view = render_set_result(
        "bot-ui",
        &TodoSetResponse {
            list: Some(list.clone()),
            cleared: false,
            archived_previous_id: Some("tda_prev".to_owned()),
        },
        ColorMode::Plain,
        Some(100),
    );
    assert!(set_view.contains("tda_prev"));
    assert!(set_view.contains("Build CLI"));

    let upd_view = render_update_result(
        &TodoUpdateResponse { list: list.clone() },
        ColorMode::Plain,
        Some(100),
    );
    assert!(upd_view.contains("Updated Bot Todo: bot-ui"));

    let cleared = render_clear(
        &TodoClearResponse {
            bot_id,
            cleared: true,
            archive_id: Some("tda_1111222233334444".to_owned()),
        },
        ColorMode::Plain,
    );
    assert!(cleared.contains("tda_1111222233334444"));

    let changed_sig = build_changed_signal(&list, TodoChangeKind::Updated, vec![2]);
    let watch_changed = render_watch_changed(&changed_sig, 1_700_000_002_000, ColorMode::Plain);
    assert!(watch_changed.contains("bot-ui"));
    assert!(watch_changed.contains("updated"));
    assert!(watch_changed.contains("1 blocked"));

    let archived_sig = build_archived_signal(&archive);
    let watch_archived = render_watch_archived(&archived_sig, 1_700_000_009_000, ColorMode::Plain);
    assert!(watch_archived.contains("archived:completed"));
    assert!(watch_archived.contains("tda_aaaabbbbccccdddd"));
    Ok(())
}

#[test]
fn mark_cli_rejects_conflicting_clear_refs_and_ref_flags() {
    use clap::Parser as _;
    use om_ext_todo::cli::TodoCli;

    let parsed = TodoCli::try_parse_from([
        "om-todo",
        "mark",
        "bot-ui",
        "1",
        "done",
        "--clear-refs",
        "--ref",
        "blob:b_1",
    ]);
    assert!(
        parsed.is_err(),
        "combining --clear-refs and --ref must fail clap validation"
    );
}
