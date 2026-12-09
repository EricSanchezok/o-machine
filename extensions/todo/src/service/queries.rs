// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Read-only Control Plane queries, health probes, and paginated export on [`TodoService`].

use serde_json::{Value, json};

use crate::config::TodoRuntimeConfig;
use crate::contract::{
    ExportFormat, MAX_EXPORT_RECORDS, MAX_LIST_LIMIT, Result, TodoArchiveRecord,
    TodoConfigTestReport, TodoError, TodoExportRequest, TodoExportResponse, TodoGetRequest,
    TodoGetResponse, TodoHistoryGetRequest, TodoHistoryGetResponse, TodoHistoryListRequest,
    TodoHistoryListResponse, TodoList, TodoListRequest, TodoListResponse, TodoListSummary,
    TodoStatusReport,
};
use crate::render::render_markdown_export;
use crate::service::TodoService;

impl TodoService {
    /// Serves `todo.status`.
    pub async fn status(&self) -> Result<TodoStatusReport> {
        let (cfg, config_revision) = self.config_snapshot();
        let counts = self.store.counts().await?;
        let diag = self.store.diagnostics().await?;
        Ok(TodoStatusReport {
            counts,
            max_items: cfg.max_items,
            max_inject_bytes: cfg.max_inject_bytes,
            archive_retention_days: cfg.archive_retention_days,
            config_revision,
            schema_version: diag.schema_version,
            db_size_bytes: diag.db_size_bytes,
        })
    }

    /// Serves `todo.test_config` (accepts optional draft `{ "values": { ... } }` overlay).
    pub async fn test_config(&self, payload: &Value) -> Result<TodoConfigTestReport> {
        let (active_cfg, _) = self.config_snapshot();
        let candidate = if let Some(values) = payload.get("values").and_then(Value::as_object) {
            TodoRuntimeConfig::from_values(values, &active_cfg)?
        } else {
            active_cfg.validate()?;
            active_cfg
        };
        let diag = self.store.diagnostics().await?;
        Ok(TodoConfigTestReport {
            ok: true,
            summary: format!(
                "todo.db v{} healthy; max_items={}, max_inject_bytes={}, archive_retention_days={}d",
                diag.schema_version,
                candidate.max_items,
                candidate.max_inject_bytes,
                candidate.archive_retention_days,
            ),
            max_items: candidate.max_items,
            max_inject_bytes: candidate.max_inject_bytes,
            archive_retention_days: candidate.archive_retention_days,
            schema_version: diag.schema_version,
        })
    }

    /// Serves `todo.list` (supporting `state`, `bot_id`, batch `bot_ids`, `has_blocked`, and `include_items`).
    pub async fn list_live(&self, req: &TodoListRequest) -> Result<TodoListResponse> {
        let page = self.store.list_live(req).await?;
        Ok(TodoListResponse {
            lists: page
                .items
                .iter()
                .map(|list| TodoListSummary::from_list(list, req.include_items))
                .collect(),
            next_cursor: page.next_cursor,
        })
    }

    /// Serves `todo.get`, optionally attaching `last_archive` when no live list exists so UIs
    /// smoothly display just-completed runs without blank screens.
    pub async fn get_live(&self, req: &TodoGetRequest) -> Result<TodoGetResponse> {
        let list = self.store.get_live(&req.bot_id).await?;
        let last_archive = if list.is_none() && req.include_last_archive {
            self.store.get_latest_history(&req.bot_id).await?
        } else {
            None
        };
        Ok(TodoGetResponse { list, last_archive })
    }

    /// Serves `todo.history.list`.
    pub async fn list_history(
        &self,
        req: &TodoHistoryListRequest,
    ) -> Result<TodoHistoryListResponse> {
        let page = self.store.list_history(req).await?;
        Ok(TodoHistoryListResponse {
            archives: page.items,
            next_cursor: page.next_cursor,
        })
    }

    /// Serves `todo.history.get`.
    pub async fn get_history(&self, req: &TodoHistoryGetRequest) -> Result<TodoHistoryGetResponse> {
        let id = req.archive_id.trim();
        if id.is_empty() {
            return Err(TodoError::InvalidArgument(
                "archive_id cannot be empty".to_owned(),
            ));
        }
        let archive = self.store.get_history(id).await?;
        Ok(TodoHistoryGetResponse { archive })
    }

    /// Serves `todo.export`, paginating cleanly up to [`MAX_EXPORT_RECORDS`] per section and
    /// setting `truncated = true` if additional pages remain.
    pub async fn export(&self, req: &TodoExportRequest) -> Result<TodoExportResponse> {
        let (live_items, live_truncated) = self.collect_all_live(req.bot_id.as_ref()).await?;
        let (history_items, history_truncated) = if req.include_history {
            self.collect_all_history(req.bot_id.as_ref()).await?
        } else {
            (Vec::new(), false)
        };
        let truncated = live_truncated || history_truncated;

        let content = match req.format {
            ExportFormat::Json => serde_json::to_string_pretty(&json!({
                "live": live_items,
                "history": history_items,
                "truncated": truncated,
            }))
            .map_err(|err| TodoError::Internal(format!("serialize todo export: {err}")))?,
            ExportFormat::Markdown => {
                render_markdown_export(&live_items, &history_items, req.include_history)
            }
        };

        Ok(TodoExportResponse {
            format: req.format,
            live_count: live_items.len(),
            history_count: history_items.len(),
            truncated,
            content,
        })
    }

    async fn collect_all_live(
        &self,
        bot_id: Option<&proto::BotId>,
    ) -> Result<(Vec<TodoList>, bool)> {
        let mut all = Vec::new();
        let mut cursor = None;
        loop {
            let remaining = MAX_EXPORT_RECORDS.saturating_sub(all.len());
            if remaining == 0 {
                return Ok((all, true));
            }
            let page = self
                .store
                .list_live(&TodoListRequest {
                    state: None,
                    bot_id: bot_id.cloned(),
                    bot_ids: Vec::new(),
                    has_blocked: None,
                    include_items: true,
                    limit: Some(remaining.min(MAX_LIST_LIMIT)),
                    cursor,
                })
                .await?;
            all.extend(page.items);
            if page.next_cursor.is_none() {
                return Ok((all, false));
            }
            if all.len() >= MAX_EXPORT_RECORDS {
                return Ok((all, true));
            }
            cursor = page.next_cursor;
        }
    }

    async fn collect_all_history(
        &self,
        bot_id: Option<&proto::BotId>,
    ) -> Result<(Vec<TodoArchiveRecord>, bool)> {
        let mut all = Vec::new();
        let mut cursor = None;
        loop {
            let remaining = MAX_EXPORT_RECORDS.saturating_sub(all.len());
            if remaining == 0 {
                return Ok((all, true));
            }
            let page = self
                .store
                .list_history(&TodoHistoryListRequest {
                    bot_id: bot_id.cloned(),
                    reason: None,
                    limit: Some(remaining.min(MAX_LIST_LIMIT)),
                    cursor,
                })
                .await?;
            all.extend(page.items);
            if page.next_cursor.is_none() {
                return Ok((all, false));
            }
            if all.len() >= MAX_EXPORT_RECORDS {
                return Ok((all, true));
            }
            cursor = page.next_cursor;
        }
    }
}
