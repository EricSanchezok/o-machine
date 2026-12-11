// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 3 (`bot`): specialist background `Bot` roster and control.

use o_machine_homie_core::contract::{BotTalkInput, BotsSnapshot};
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`BotsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_bot_snapshot(state: State<'_, HomieAppState>) -> BotsSnapshot {
    state.runtime().bot_snapshot()
}

/// Delivers an asynchronous message directly to a specialist Bot (`bot.talk`).
#[tauri::command]
pub(crate) async fn homie_bot_talk(
    state: State<'_, HomieAppState>,
    input: BotTalkInput,
) -> Result<BotsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .talk_bot(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Stops an actively running specialist Bot (`bot.stop`) and returns the refreshed roster.
#[tauri::command]
pub(crate) async fn homie_bot_stop(
    state: State<'_, HomieAppState>,
    bot_id: String,
) -> Result<BotsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .stop_bot(&bot_id)
        .await
        .map_err(|err| map_err(&err))
}

/// Permanently closes/archives a specialist Bot (`bot.close`).
#[tauri::command]
pub(crate) async fn homie_bot_close(
    state: State<'_, HomieAppState>,
    bot_id: String,
) -> Result<BotsSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .close_bot(&bot_id)
        .await
        .map_err(|err| map_err(&err))
}
