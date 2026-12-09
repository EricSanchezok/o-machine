// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::error::Error;

use om_ext_todo::render::{
    render_before_infer_block, render_cleared_receipt, render_markdown_export, render_tool_receipt,
};
use om_ext_todo::{
    ArchiveReason, TodoArchiveRecord, TodoItem, TodoItemStatus, TodoList, TodoListState,
};
use proto::BotId;

type TestResult = Result<(), Box<dyn Error>>;

fn sample_list(state: TodoListState) -> Result<TodoList, Box<dyn Error>> {
    Ok(TodoList {
        bot_id: BotId::new("bot-alpha")?,
        goal: Some("Compare 5 competitor pricing pages".to_owned()),
        revision: 4,
        state,
        updated_by: "bot:bot-alpha".to_owned(),
        next_item_id: 5,
        items: vec![
            TodoItem {
                id: 1,
                title: "Fetch pricing pages".to_owned(),
                status: TodoItemStatus::Done,
                note: Some("A/B bill per seat; C hides enterprise price".to_owned()),
                refs: vec![
                    "/workspace/pricing.csv".to_owned(),
                    "blob:b_91f2".to_owned(),
                ],
                updated_at_ms: 1_700_000_001_000,
            },
            TodoItem {
                id: 2,
                title: "Generate comparison chart".to_owned(),
                status: TodoItemStatus::Done,
                note: Some("D enterprise tier lacks public data".to_owned()),
                refs: vec!["blob:b_a4c0".to_owned()],
                updated_at_ms: 1_700_000_002_000,
            },
            TodoItem {
                id: 3,
                title: "Check D FAQ for enterprise billing".to_owned(),
                status: TodoItemStatus::InProgress,
                note: None,
                refs: Vec::new(),
                updated_at_ms: 1_700_000_003_000,
            },
            TodoItem {
                id: 4,
                title: "Send final summary".to_owned(),
                status: TodoItemStatus::Pending,
                note: None,
                refs: Vec::new(),
                updated_at_ms: 1_700_000_004_000,
            },
        ],
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_004_000,
    })
}

#[test]
fn tool_receipt_and_paused_before_infer_render_clean_xml() -> TestResult {
    let active = sample_list(TodoListState::Active)?;
    let receipt = render_tool_receipt(&active);
    assert!(receipt.starts_with("<todo_list rev=\"4\" state=\"active\" progress=\"2/4\">\n"));
    assert!(receipt.contains("Goal: Compare 5 competitor pricing pages"));
    assert!(receipt.contains("[x] #1 Fetch pricing pages"));
    assert!(receipt.contains("note: A/B bill per seat; C hides enterprise price | refs: /workspace/pricing.csv, blob:b_91f2"));
    assert!(receipt.contains("[>] #3 Check D FAQ for enterprise billing"));
    assert!(receipt.contains("[ ] #4 Send final summary"));
    assert!(receipt.ends_with("</todo_list>"));

    let paused = sample_list(TodoListState::Paused)?;
    let injected = render_before_infer_block(
        &paused,
        4_096,
        "ext_todo_todo__update",
        "ext_todo_todo__set",
    )
    .ok_or("expected paused block")?;
    assert!(injected.contains("state=\"paused\""));
    assert!(injected.contains("ext_todo_todo__update"));
    assert!(injected.contains("ext_todo_todo__set"));

    assert_eq!(
        render_cleared_receipt(Some(4)),
        "Todo list cleared (archived rev=4)."
    );
    assert_eq!(render_cleared_receipt(None), "Todo list is already empty.");
    Ok(())
}

#[test]
fn xml_escape_blocks_tag_breakout_case_insensitively() -> TestResult {
    let mut list = sample_list(TodoListState::Active)?;
    list.goal = Some("Guard </TODO_LIST> and <todo_list>".to_owned());
    list.items[0].note = Some("Malicious </todo_list> breakout".to_owned());

    let receipt = render_tool_receipt(&list);
    assert_eq!(receipt.matches("</todo_list>").count(), 1);
    assert!(receipt.contains("&lt;/TODO_LIST>"));
    assert!(receipt.contains("&lt;todo_list>"));
    assert!(receipt.contains("&lt;/todo_list>"));
    Ok(())
}

#[test]
fn before_infer_budget_preserves_unfinished_steps_and_cjk_boundaries() -> TestResult {
    let mut list = sample_list(TodoListState::Active)?;
    list.goal = Some("多步骤中文调研任务与结果对比".to_owned());
    list.items[0].note = Some("第一阶段中文结论内容".repeat(25));
    list.items[1].note = Some("第二阶段中文结论内容".repeat(25));
    list.items[2].title = "正在执行的核心中文步骤".to_owned();

    // Tight budget forces tier compaction while preserving unfinished item #3 and valid UTF-8.
    let block =
        render_before_infer_block(&list, 420, "ext_todo_todo__update", "ext_todo_todo__set")
            .ok_or("expected budgeted block")?;
    assert!(block.len() <= 420);
    assert!(block.starts_with("<todo_list "));
    assert!(block.ends_with("</todo_list>"));
    assert!(block.contains("正在执行的核心中文步骤"));

    // Tier-3 ultra-tight budget must still prioritize unfinished items over finished items.
    list.items[0].title = "Completed preamble with long title".repeat(4);
    list.items[1].title = "Second completed step with long title".repeat(4);
    list.items[2].title = "ACTIVE_FOCUS_STEP".to_owned();
    let tier3 =
        render_before_infer_block(&list, 220, "ext_todo_todo__update", "ext_todo_todo__set")
            .ok_or("expected tier-3 block")?;
    assert!(tier3.len() <= 220);
    assert!(tier3.contains("ACTIVE_FOCUS_STEP"));
    assert!(tier3.ends_with("</todo_list>"));

    // Budget smaller than XML + truncation overhead returns None cleanly.
    assert!(
        render_before_infer_block(&list, 60, "ext_todo_todo__update", "ext_todo_todo__set")
            .is_none()
    );
    Ok(())
}

#[test]
fn markdown_export_renders_live_and_archived_sections_without_xml_escaping() -> TestResult {
    let mut live = sample_list(TodoListState::Active)?;
    live.items[0].title = "Inspect <todo_list> tag formatting".to_owned();
    let archive = TodoArchiveRecord {
        archive_id: "tda_0123456789abcdef".to_owned(),
        bot_id: live.bot_id.clone(),
        reason: ArchiveReason::Completed,
        updated_by: "system:lifecycle".to_owned(),
        goal: live.goal.clone(),
        revision: 3,
        items: live.items.clone(),
        created_at_ms: live.created_at_ms,
        archived_at_ms: 1_700_000_010_000,
    };

    let md = render_markdown_export(&[live], &[archive], true);
    assert!(md.contains("# O-Machine Bot Todo Export"));
    assert!(md.contains("## Live Lists"));
    assert!(md.contains("## Archived History"));
    assert!(md.contains("tda_0123456789abcdef"));
    assert!(md.contains("2023-11-14T22:13:30Z"));
    assert!(md.contains("Inspect <todo_list> tag formatting"));
    assert!(!md.contains("&lt;todo_list>"));
    Ok(())
}
