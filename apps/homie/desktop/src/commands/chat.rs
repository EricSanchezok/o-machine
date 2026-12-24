// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 2 (`chat`): channel timeline, multimodal send, history, and search.

use o_machine_homie_core::contract::{
    AttachmentPage, AttachmentQuery, AttachmentReference, ChatHistoryInput, ChatMessage,
    ChatSearchInput, ChatSearchResult, ChatSnapshot, SendMessageInput,
};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`ChatSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_chat_snapshot(state: State<'_, HomieAppState>) -> ChatSnapshot {
    state.runtime().chat_snapshot()
}

/// Produces a bounded native view. No authored program or credentials cross IPC.
#[tauri::command]
pub(crate) async fn homie_interactive_answer(
    state: State<'_, HomieAppState>,
    session: String,
    request: o_machine_homie_core::AnswerRequest,
) -> Result<o_machine_homie_core::AnswerView, HomieErrorPayload> {
    state
        .runtime()
        .interactive_answer(&session, request)
        .await
        .map_err(|err| map_err(&err))
}

/// Submits a new user message (`Priority::High` or `Urgent`) with optional local file attachments.
#[tauri::command]
pub(crate) async fn homie_chat_send(
    state: State<'_, HomieAppState>,
    input: SendMessageInput,
) -> Result<ChatSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .send_message(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Cancels one specific active Foreground trajectory (`Some(turn_id)`) or cancels all active
/// trajectories & purges queued inputs (`None`) for Homie's channel.
#[tauri::command]
pub(crate) async fn homie_chat_cancel(
    state: State<'_, HomieAppState>,
    turn_id: Option<u64>,
) -> Result<(), HomieErrorPayload> {
    state
        .runtime()
        .cancel_turn(turn_id)
        .await
        .map_err(|err| map_err(&err))
}

/// Paginates older persisted `Timeline::Channel` messages strictly before a cursor event ID.
#[tauri::command]
pub(crate) async fn homie_chat_load_history(
    state: State<'_, HomieAppState>,
    input: ChatHistoryInput,
) -> Result<ChatSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .load_history(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Searches persisted `Timeline::Channel` messages via `event.search`.
#[tauri::command]
pub(crate) async fn homie_chat_search(
    state: State<'_, HomieAppState>,
    input: ChatSearchInput,
) -> Result<ChatSearchResult, HomieErrorPayload> {
    state
        .runtime()
        .search_history(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// List a bounded page of files from the active conversation.
#[tauri::command]

pub(crate) async fn homie_chat_attachments(
    state: State<'_, HomieAppState>,
    input: AttachmentQuery,
) -> Result<AttachmentPage, HomieErrorPayload> {
    state
        .runtime()
        .chat_attachments(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Find the exact source of an attachment.
#[tauri::command]

pub(crate) async fn homie_chat_attachment_source(
    state: State<'_, HomieAppState>,
    input: AttachmentReference,
) -> Result<ChatMessage, HomieErrorPayload> {
    state
        .runtime()
        .chat_attachment_source(&input)
        .await
        .map_err(|err| map_err(&err))
}
