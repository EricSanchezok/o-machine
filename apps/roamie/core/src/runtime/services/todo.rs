// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{RuntimeError, RuntimeResult, ServiceView, Target};
use crate::RoamieError;
use om_ext_todo::contract::{
    CONTROL_LIST, CONTROL_UPDATE, TodoItemPatch, TodoItemStatus, TodoListRequest, TodoListResponse,
    TodoListState, TodoProgress, TodoUpdateRequest, TodoUpdateResponse,
};
use proto::BotId;
use serde::Serialize;

const INTERFACE: &str = "todo@1.0";

impl super::SessionHandle {
    pub async fn review_todo(
        &self,
        target: crate::runtime::CompletionTarget,
    ) -> RuntimeResult<crate::runtime::CompletionReview> {
        self.control(|client| async move { Ok(target.review(&client).await?) })
            .await
    }

    pub async fn confirm_todo(
        &self,
        review: crate::runtime::CompletionReview,
    ) -> RuntimeResult<()> {
        self.control(|client| async move { Ok(review.confirm(&client).await?) })
            .await
    }
}

#[derive(Serialize)]
pub struct Page {
    lists: Vec<List>,
    next_cursor: Option<String>,
}
#[derive(Serialize)]
struct List {
    bot_id: BotId,
    goal: Option<String>,
    revision: String,
    state: TodoListState,
    progress: TodoProgress,
    items: Vec<Item>,
}
#[derive(Serialize)]
struct Item {
    id: u32,
    title: String,
    note: Option<String>,
    status: TodoItemStatus,
}

pub(super) async fn list(target: Target<'_>, cursor: Option<String>) -> RuntimeResult<ServiceView> {
    let request = TodoListRequest {
        cursor,
        include_items: true,
        limit: Some(20),
        ..Default::default()
    };
    let response: TodoListResponse = target.call(INTERFACE, CONTROL_LIST, request).await?;
    let lists = response
        .lists
        .into_iter()
        .map(|list| List {
            bot_id: list.bot_id,
            goal: list.goal,
            revision: list.revision.to_string(),
            state: list.state,
            progress: list.progress,
            items: list
                .items
                .unwrap_or_default()
                .into_iter()
                .map(|item| Item {
                    id: item.id,
                    title: item.title,
                    note: item.note,
                    status: item.status,
                })
                .collect(),
        })
        .collect();
    Ok(ServiceView::Todos(Page {
        lists,
        next_cursor: response.next_cursor,
    }))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    id: u32,
    status: TodoItemStatus,
    title: String,
    note: String,
}

pub(super) async fn update(
    target: Target<'_>,
    bot_id: BotId,
    revision: String,
    edit: Edit,
) -> RuntimeResult<ServiceView> {
    use om_ext_todo::contract::{normalize_note, normalize_title};
    let title = normalize_title(&edit.title).map_err(|_| RoamieError::InvalidTransition)?;
    let note = normalize_note(&edit.note).map_err(|_| RoamieError::InvalidTransition)?;
    let expected = revision
        .parse()
        .map_err(|_| RoamieError::InvalidTransition)?;
    let request = TodoUpdateRequest {
        bot_id: bot_id.clone(),
        expected_revision: Some(expected),
        goal: None,
        add: vec![],
        updates: vec![TodoItemPatch {
            id: edit.id,
            status: Some(edit.status),
            title: Some(title.clone()),
            note: Some(note.clone().unwrap_or_default()),
            refs: None,
        }],
    };
    let response: TodoUpdateResponse = target.call(INTERFACE, CONTROL_UPDATE, request).await?;
    if response.list.bot_id != bot_id
        || response.list.revision < expected
        || !response.list.items.iter().any(|entry| {
            entry.id == edit.id
                && entry.status == edit.status
                && entry.title == title
                && entry.note == note
        })
    {
        return Err(RuntimeError::Protocol);
    }
    Ok(ServiceView::Saved(()))
}
