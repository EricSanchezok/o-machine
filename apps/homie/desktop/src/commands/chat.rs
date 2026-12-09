// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for the `panel` chat timeline view.

use o_machine_homie_core::contract::{ChatSnapshot, SendMessageInput};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`ChatSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_chat_get_snapshot(state: State<'_, HomieAppState>) -> ChatSnapshot {
    state.runtime().chat_snapshot()
}

/// Submits a new chat message (`Priority::High` or `Urgent`).
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_chat_send_message(
    state: State<'_, HomieAppState>,
    input: SendMessageInput,
) -> Result<(), HomieErrorPayload> {
    state
        .runtime()
        .send_message(&input)
        .map_err(|err| map_err(&err))
}

/// Cancels the active Foreground turn.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_chat_cancel_turn(state: State<'_, HomieAppState>) -> Result<(), HomieErrorPayload> {
    state.runtime().cancel_turn().map_err(|err| map_err(&err))
}
