// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mutating operations (`set`, `update`, `clear`) on [`TodoService`] with atomic CAS revision
//! checking, `updated_by` attribution, and lock-free outbound signal emission.

use std::collections::HashSet;

use proto::BotId;

use crate::contract::{
    ArchiveReason, Result, TOOL_SET, TodoChangeKind, TodoClearRequest, TodoClearResponse,
    TodoError, TodoItem, TodoItemDraft, TodoItemInsertion, TodoItemPatch, TodoList, TodoListState,
    TodoProgress, TodoSetInput, TodoSetRequest, TodoSetResponse, TodoUpdateInput,
    TodoUpdateRequest, TodoUpdateResponse, normalize_goal, normalize_note, normalize_refs,
    normalize_title,
};
use crate::service::{TodoService, now_ms};

/// Outcome of a Bot or Control Plane `set` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoSetOutcome {
    /// A non-empty list was created or replaced.
    Saved {
        /// Persisted live list with assigned monotonic `revision`.
        list: TodoList,
        /// Archive ID of the replaced predecessor list, if one existed.
        archived_previous_id: Option<String>,
    },
    /// The list was cleared (`items: []`).
    Cleared {
        /// Archived revision if a live list existed.
        archived_revision: Option<u64>,
        /// Archive ID if a live list existed.
        archived_id: Option<String>,
    },
}

impl TodoService {
    /// Creates, replaces, or clears (`items: []`) a Bot's todo list with optional atomic CAS.
    pub async fn set_list(
        &self,
        bot_id: &BotId,
        input: TodoSetInput,
        updated_by: &str,
        expected_revision: Option<u64>,
    ) -> Result<TodoSetOutcome> {
        let (cfg, _) = self.config_snapshot();
        if input.items.len() > cfg.max_items {
            return Err(TodoError::InvalidArgument(format!(
                "todo list cannot exceed {} items (got {}); consolidate related steps or replace the list",
                cfg.max_items,
                input.items.len()
            )));
        }
        let goal = match input.goal.as_deref() {
            Some(raw) => normalize_goal(raw)?,
            None => None,
        };
        let now = now_ms();

        if input.items.is_empty() {
            return self
                .clear_via_set(bot_id, updated_by, expected_revision, now)
                .await;
        }

        let (items, changed_ids) = build_items_from_drafts(input.items, now)?;
        let candidate = TodoList {
            bot_id: bot_id.clone(),
            goal,
            revision: 0,
            state: derive_active_state(&items),
            updated_by: updated_by.to_owned(),
            next_item_id: u32::try_from(items.len() + 1).unwrap_or(u32::MAX),
            items,
            created_at_ms: now,
            updated_at_ms: now,
        };

        let lock = self.bot_lock(bot_id);
        let guard = lock.lock().await;
        let saved = self
            .store
            .replace_live(candidate, expected_revision, now)
            .await?;
        self.cache_insert(saved.list.clone());
        drop(guard);

        let change_kind = if saved.list.state == TodoListState::Completed {
            TodoChangeKind::Completed
        } else if saved.archived_previous.is_some() {
            TodoChangeKind::Replaced
        } else {
            TodoChangeKind::Created
        };

        let archived_previous_id = saved
            .archived_previous
            .as_ref()
            .map(|a| a.archive_id.clone());
        if let Some(archived) = saved.archived_previous {
            self.emit_archived_signal(&archived).await;
        }
        self.emit_changed_signal(&saved.list, change_kind, changed_ids)
            .await;

        Ok(TodoSetOutcome::Saved {
            list: saved.list,
            archived_previous_id,
        })
    }

    async fn clear_via_set(
        &self,
        bot_id: &BotId,
        updated_by: &str,
        expected_revision: Option<u64>,
        now: i64,
    ) -> Result<TodoSetOutcome> {
        let lock = self.bot_lock(bot_id);
        let guard = lock.lock().await;
        let archived = self
            .store
            .archive_and_delete_live(
                bot_id,
                ArchiveReason::Cleared,
                updated_by,
                expected_revision,
                now,
            )
            .await?;
        self.cache_remove(bot_id);
        drop(guard);
        drop(lock);
        self.evict_bot_lock(bot_id);

        let (archived_revision, archived_id) = if let Some(archive) = archived {
            let rev = archive.revision;
            let id = archive.archive_id.clone();
            self.emit_archived_signal(&archive).await;
            (Some(rev), Some(id))
        } else {
            (None, None)
        };
        Ok(TodoSetOutcome::Cleared {
            archived_revision,
            archived_id,
        })
    }

    /// Updates existing items in place (preserving omitted fields) and optionally inserts or
    /// appends new items with optional atomic CAS (Bot capability path).
    pub async fn update_list(
        &self,
        bot_id: &BotId,
        input: TodoUpdateInput,
        updated_by: &str,
        expected_revision: Option<u64>,
    ) -> Result<TodoList> {
        let wire_set = self.wire_tool_name(TOOL_SET);
        self.update_list_inner(
            bot_id,
            input,
            updated_by,
            expected_revision,
            &wire_set,
            false,
        )
        .await
    }

    async fn update_list_inner(
        &self,
        bot_id: &BotId,
        input: TodoUpdateInput,
        updated_by: &str,
        expected_revision: Option<u64>,
        set_action_hint: &str,
        preserve_paused: bool,
    ) -> Result<TodoList> {
        if input.goal.is_none() && input.updates.is_empty() && input.add.is_empty() {
            return Err(TodoError::InvalidArgument(
                "provide at least one of 'goal', 'updates', or 'add'".to_owned(),
            ));
        }

        let (cfg, _) = self.config_snapshot();
        let now = now_ms();

        let lock = self.bot_lock(bot_id);
        let guard = lock.lock().await;

        let mut list = self.store.get_live(bot_id).await?.ok_or_else(|| {
            TodoError::NotFound(format!(
                "no active todo list exists yet; call `{set_action_hint}` first to create one"
            ))
        })?;

        if let Some(exp) = expected_revision
            && list.revision != exp
        {
            return Err(TodoError::Conflict(format!(
                "revision conflict for bot '{bot_id}': expected rev {exp}, current rev is {}",
                list.revision
            )));
        }

        let prior_state = list.state;
        let changed_ids =
            apply_update_input(&mut list, input, cfg.max_items, set_action_hint, now)?;
        let next_state = derive_active_state(&list.items);
        list.state = if preserve_paused
            && prior_state == TodoListState::Paused
            && next_state == TodoListState::Active
        {
            TodoListState::Paused
        } else {
            next_state
        };
        list.updated_by = updated_by.to_owned();
        list.updated_at_ms = now;

        let persisted = self.store.update_live(list, expected_revision).await?;
        self.cache_insert(persisted.clone());
        drop(guard);

        let change_kind = if persisted.state == TodoListState::Completed {
            TodoChangeKind::Completed
        } else {
            TodoChangeKind::Updated
        };
        self.emit_changed_signal(&persisted, change_kind, changed_ids)
            .await;

        Ok(persisted)
    }

    /// Serves Control Plane `todo.set`.
    pub async fn control_set(
        &self,
        req: TodoSetRequest,
        updated_by: &str,
    ) -> Result<TodoSetResponse> {
        let input = TodoSetInput {
            goal: req.goal,
            items: req.items,
        };
        match self
            .set_list(&req.bot_id, input, updated_by, req.expected_revision)
            .await?
        {
            TodoSetOutcome::Saved {
                list,
                archived_previous_id,
            } => Ok(TodoSetResponse {
                list: Some(list),
                cleared: false,
                archived_previous_id,
            }),
            TodoSetOutcome::Cleared { archived_id, .. } => Ok(TodoSetResponse {
                list: None,
                cleared: true,
                archived_previous_id: archived_id,
            }),
        }
    }

    /// Serves Control Plane `todo.update`.
    pub async fn control_update(
        &self,
        req: TodoUpdateRequest,
        updated_by: &str,
    ) -> Result<TodoUpdateResponse> {
        let input = TodoUpdateInput {
            goal: req.goal,
            updates: req.updates,
            add: req.add,
        };
        let list = self
            .update_list_inner(
                &req.bot_id,
                input,
                updated_by,
                req.expected_revision,
                "todo.set",
                true,
            )
            .await?;
        Ok(TodoUpdateResponse { list })
    }

    /// Serves Control Plane `todo.clear` (operator/extension administrative archive + clear).
    pub async fn clear_live(
        &self,
        req: &TodoClearRequest,
        updated_by: &str,
    ) -> Result<TodoClearResponse> {
        let lock = self.bot_lock(&req.bot_id);
        let guard = lock.lock().await;
        let now = now_ms();

        let archived = self
            .store
            .archive_and_delete_live(
                &req.bot_id,
                ArchiveReason::OperatorCleared,
                updated_by,
                req.expected_revision,
                now,
            )
            .await?;
        self.cache_remove(&req.bot_id);
        drop(guard);
        drop(lock);
        self.evict_bot_lock(&req.bot_id);

        let (cleared, archive_id) = if let Some(archive) = archived {
            let id = archive.archive_id.clone();
            self.emit_archived_signal(&archive).await;
            (true, Some(id))
        } else {
            (false, None)
        };
        Ok(TodoClearResponse {
            bot_id: req.bot_id.clone(),
            cleared,
            archive_id,
        })
    }
}

fn build_items_from_drafts(
    drafts: Vec<TodoItemDraft>,
    now: i64,
) -> Result<(Vec<TodoItem>, Vec<u32>)> {
    let mut items = Vec::with_capacity(drafts.len());
    let mut changed_ids = Vec::with_capacity(drafts.len());
    for (idx, draft) in drafts.into_iter().enumerate() {
        let id = u32::try_from(idx + 1)
            .map_err(|_| TodoError::InvalidArgument("item count exceeds u32 range".to_owned()))?;
        let title = normalize_title(&draft.title)?;
        let note = match draft.note.as_deref() {
            Some(raw) => normalize_note(raw)?,
            None => None,
        };
        let refs = normalize_refs(&draft.refs)?;
        changed_ids.push(id);
        items.push(TodoItem {
            id,
            title,
            status: draft.status,
            note,
            refs,
            updated_at_ms: now,
        });
    }
    Ok((items, changed_ids))
}

fn apply_update_input(
    list: &mut TodoList,
    input: TodoUpdateInput,
    max_items: usize,
    set_action_hint: &str,
    now: i64,
) -> Result<Vec<u32>> {
    validate_patch_targets(&list.items, &input.updates, set_action_hint)?;
    if list.items.len() + input.add.len() > max_items {
        return Err(TodoError::InvalidArgument(format!(
            "adding {} item(s) to {} existing item(s) exceeds the {max_items}-item limit; consolidate related steps or replace the list",
            input.add.len(),
            list.items.len(),
        )));
    }

    if let Some(ref raw_goal) = input.goal {
        list.goal = normalize_goal(raw_goal)?;
    }

    let mut changed_ids = Vec::with_capacity(input.updates.len() + input.add.len());
    for patch in input.updates {
        if let Some(item) = list.items.iter_mut().find(|it| it.id == patch.id) {
            apply_item_patch(item, &patch, now)?;
            changed_ids.push(patch.id);
        }
    }

    for insertion in &input.add {
        let new_id = apply_item_insertion(list, insertion, now)?;
        changed_ids.push(new_id);
    }

    Ok(changed_ids)
}

fn validate_patch_targets(
    items: &[TodoItem],
    updates: &[TodoItemPatch],
    wire_set: &str,
) -> Result<()> {
    let mut seen_ids = HashSet::with_capacity(updates.len());
    for patch in updates {
        if !seen_ids.insert(patch.id) {
            return Err(TodoError::InvalidArgument(format!(
                "duplicate item id #{} in updates",
                patch.id
            )));
        }
        if !items.iter().any(|item| item.id == patch.id) {
            return Err(TodoError::NotFound(format!(
                "item #{} does not exist ({}); pass valid IDs or call `{wire_set}` to replace the list",
                patch.id,
                format_valid_ids(items)
            )));
        }
    }
    Ok(())
}

fn apply_item_patch(item: &mut TodoItem, patch: &TodoItemPatch, now: i64) -> Result<()> {
    if let Some(status) = patch.status {
        item.status = status;
    }
    if let Some(ref raw_title) = patch.title {
        item.title = normalize_title(raw_title)?;
    }
    if let Some(ref raw_note) = patch.note {
        item.note = normalize_note(raw_note)?;
    }
    if let Some(ref raw_refs) = patch.refs {
        item.refs = normalize_refs(raw_refs)?;
    }
    item.updated_at_ms = now;
    Ok(())
}

fn apply_item_insertion(
    list: &mut TodoList,
    insertion: &TodoItemInsertion,
    now: i64,
) -> Result<u32> {
    let title = normalize_title(&insertion.title)?;
    let note = match insertion.note.as_deref() {
        Some(raw) => normalize_note(raw)?,
        None => None,
    };
    let refs = normalize_refs(&insertion.refs)?;
    let new_id = list.next_item_id;
    list.next_item_id = list.next_item_id.saturating_add(1);
    let new_item = TodoItem {
        id: new_id,
        title,
        status: insertion.status,
        note,
        refs,
        updated_at_ms: now,
    };
    if let Some(after_id) = insertion.after_id {
        let pos = list
            .items
            .iter()
            .position(|it| it.id == after_id)
            .ok_or_else(|| {
                TodoError::NotFound(format!(
                    "after_id #{after_id} does not exist ({})",
                    format_valid_ids(&list.items)
                ))
            })?;
        list.items.insert(pos + 1, new_item);
    } else {
        list.items.push(new_item);
    }
    Ok(new_id)
}

fn derive_active_state(items: &[TodoItem]) -> TodoListState {
    if TodoProgress::from_items(items).is_all_terminal() {
        TodoListState::Completed
    } else {
        TodoListState::Active
    }
}

fn format_valid_ids(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "list is empty".to_owned();
    }
    let ids = items
        .iter()
        .map(|it| format!("#{}", it.id))
        .collect::<Vec<_>>()
        .join(", ");
    format!("valid IDs: {ids}")
}
