// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;

use om_ext_todo::{
    TodoControlClient as _, TodoGetRequest, TodoItemDraft, TodoItemStatus, TodoSetRequest,
    completion::{CompletionReview, CompletionTarget},
};
use proto::control::BotSpawnRequest;
use serde_json::json;
use tempfile::tempdir;

use crate::{TestResult, harness::TodoHarness};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirming_a_review_changes_only_the_authorized_item_once() -> TestResult {
    let dir = tempdir()?;
    let rig = TodoHarness::start(dir.path(), 100_000).await?;
    let bot = rig
        .admin
        .bots()
        .spawn(&BotSpawnRequest {
            name: "trip".into(),
            role: "Organize day trips".into(),
            instructions: None,
            policy: None,
            model: None,
            reasoning_effort: None,
            labels: BTreeMap::new(),
            parts: None,
        })
        .await?;
    let read = TodoGetRequest {
        bot_id: bot.id.clone(),
        include_last_archive: false,
    };
    let list = rig
        .admin
        .todo_set(&TodoSetRequest {
            bot_id: bot.id.clone(),
            expected_revision: Some(0),
            goal: Some("Day trip".into()),
            items: ["Check the price", "Pick a time"]
                .into_iter()
                .map(|title| TodoItemDraft {
                    title: title.into(),
                    status: TodoItemStatus::Pending,
                    note: None,
                    refs: Vec::new(),
                })
                .collect(),
        })
        .await?
        .list
        .ok_or("missing list")?;

    let target: CompletionTarget = serde_json::from_value(json!({
        "bot": bot.id, "item": 1, "revision": list.revision.to_string()
    }))?;
    let review = target.clone().review(&rig.admin).await?;
    let details = serde_json::to_value(&review)?;
    assert_eq!(details["title"], "Check the price");
    assert_eq!(details["goal"], "Day trip");
    assert_eq!(details["owner"], "ext:todo");
    assert_eq!(details["namespace"], "todo");

    for field in ["namespace", "owner", "title", "goal"] {
        let mut altered = details.clone();
        altered[field] = json!("ext:other");
        let altered: CompletionReview = serde_json::from_value(altered)?;
        assert!(altered.confirm(&rig.admin).await.is_err());
    }
    let before = rig
        .admin
        .todo_get(&read)
        .await?
        .list
        .ok_or("missing list")?;
    assert_eq!(before.revision, list.revision);
    assert!(
        before
            .items
            .iter()
            .all(|i| i.status == TodoItemStatus::Pending)
    );

    let replay: CompletionReview = serde_json::from_value(details)?;
    review.confirm(&rig.admin).await?;
    assert!(replay.confirm(&rig.admin).await.is_err());
    assert!(target.review(&rig.admin).await.is_err());
    let after = rig
        .admin
        .todo_get(&read)
        .await?
        .list
        .ok_or("missing list")?;
    assert_eq!(after.revision, list.revision + 1);
    assert_eq!(after.items[0].status, TodoItemStatus::Done);
    assert_eq!(after.items[1], list.items[1]);
    rig.shutdown().await
}
