// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `todo.*` Control Plane extension trait for [`sdk::OMachineClient`], sharing
//! exact [`crate::contract`] DTOs with [`crate::TodoManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_CLEAR, CONTROL_EXPORT, CONTROL_GET, CONTROL_HISTORY_GET, CONTROL_HISTORY_LIST,
    CONTROL_LIST, CONTROL_SET, CONTROL_STATUS, CONTROL_TEST_CONFIG, CONTROL_UPDATE,
    TODO_CONTROL_NAMESPACE, TodoClearRequest, TodoClearResponse, TodoConfigTestReport,
    TodoExportRequest, TodoExportResponse, TodoGetRequest, TodoGetResponse, TodoHistoryGetRequest,
    TodoHistoryGetResponse, TodoHistoryListRequest, TodoHistoryListResponse, TodoListRequest,
    TodoListResponse, TodoSetRequest, TodoSetResponse, TodoStatusReport, TodoUpdateRequest,
    TodoUpdateResponse,
};

/// Typed `todo.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait TodoControlClient {
    /// Fetches live/paused/completed/archived counts, active config, and `todo.db` diagnostics (`"todo.status"`).
    async fn todo_status(&self) -> sdk::Result<TodoStatusReport>;

    /// Invokes the configuration and SQLite health probe (`"todo.test_config"`).
    async fn todo_test_config(&self) -> sdk::Result<TodoConfigTestReport>;

    /// Lists live Bot todo lists with optional filters, inline items, and cursor pagination (`"todo.list"`).
    async fn todo_list(&self, req: &TodoListRequest) -> sdk::Result<TodoListResponse>;

    /// Fetches one Bot's live todo list and optional most recent archived snapshot (`"todo.get"`).
    async fn todo_get(&self, req: &TodoGetRequest) -> sdk::Result<TodoGetResponse>;

    /// Creates, replaces, or clears one Bot's live todo list with optional CAS revision (`"todo.set"`).
    async fn todo_set(&self, req: &TodoSetRequest) -> sdk::Result<TodoSetResponse>;

    /// Partially patches or inserts items in one Bot's live todo list with optional CAS revision (`"todo.update"`).
    async fn todo_update(&self, req: &TodoUpdateRequest) -> sdk::Result<TodoUpdateResponse>;

    /// Administratively archives and clears one Bot's live todo list (`"todo.clear"`).
    async fn todo_clear(&self, req: &TodoClearRequest) -> sdk::Result<TodoClearResponse>;

    /// Lists immutable archived todo snapshots newest-first (`"todo.history.list"`).
    async fn todo_history_list(
        &self,
        req: &TodoHistoryListRequest,
    ) -> sdk::Result<TodoHistoryListResponse>;

    /// Fetches one immutable archived snapshot by `archive_id` (`"todo.history.get"`).
    async fn todo_history_get(
        &self,
        req: &TodoHistoryGetRequest,
    ) -> sdk::Result<TodoHistoryGetResponse>;

    /// Exports live and optionally archived todo lists as JSON or Markdown (`"todo.export"`).
    async fn todo_export(&self, req: &TodoExportRequest) -> sdk::Result<TodoExportResponse>;
}

impl TodoControlClient for OMachineClient {
    async fn todo_status(&self) -> sdk::Result<TodoStatusReport> {
        call_empty(self, CONTROL_STATUS).await
    }

    async fn todo_test_config(&self) -> sdk::Result<TodoConfigTestReport> {
        call_empty(self, CONTROL_TEST_CONFIG).await
    }

    async fn todo_list(&self, req: &TodoListRequest) -> sdk::Result<TodoListResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_LIST, req).await
    }

    async fn todo_get(&self, req: &TodoGetRequest) -> sdk::Result<TodoGetResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_GET, req).await
    }

    async fn todo_set(&self, req: &TodoSetRequest) -> sdk::Result<TodoSetResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_SET, req).await
    }

    async fn todo_update(&self, req: &TodoUpdateRequest) -> sdk::Result<TodoUpdateResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_UPDATE, req).await
    }

    async fn todo_clear(&self, req: &TodoClearRequest) -> sdk::Result<TodoClearResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_CLEAR, req).await
    }

    async fn todo_history_list(
        &self,
        req: &TodoHistoryListRequest,
    ) -> sdk::Result<TodoHistoryListResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_HISTORY_LIST, req).await
    }

    async fn todo_history_get(
        &self,
        req: &TodoHistoryGetRequest,
    ) -> sdk::Result<TodoHistoryGetResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_HISTORY_GET, req).await
    }

    async fn todo_export(&self, req: &TodoExportRequest) -> sdk::Result<TodoExportResponse> {
        call_typed(self, TODO_CONTROL_NAMESPACE, CONTROL_EXPORT, req).await
    }
}

async fn call_empty<Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
) -> sdk::Result<Resp> {
    let op = format!("{TODO_CONTROL_NAMESPACE}.{action}");
    let raw = client.control_ok(&op, json!({})).await?;
    decode_response(&op, raw)
}

pub(crate) async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
    client: &OMachineClient,
    namespace: &str,
    action: &str,
    req: &Req,
) -> sdk::Result<Resp> {
    let op = format!("{namespace}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}': {err}")))?;
    let raw = client.control_ok(&op, body).await?;
    decode_response(&op, raw)
}

fn decode_response<Resp: DeserializeOwned>(op: &str, raw: Value) -> sdk::Result<Resp> {
    serde_json::from_value(raw)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response: {err}")))
}
