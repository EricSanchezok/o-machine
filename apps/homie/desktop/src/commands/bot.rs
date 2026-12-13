// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 3 (`bot`): specialist background `Bot` roster, thread streaming,
//! multimodal spawn/talk, profile/policy patching, Utility re-summarization, and lifecycle control.

use o_machine_homie_core::contract::{
    BotCapabilityGroupItem, BotHistoryInput, BotPatchInput, BotQueryInput, BotQueryPage,
    BotSpawnInput, BotTalkInput, BotThreadSnapshot, BotsSnapshot,
};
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

/// Queries active or archived specialist Bots (`bot.query`).
#[tauri::command]
pub(crate) async fn homie_bot_query(
    state: State<'_, HomieAppState>,
    input: BotQueryInput,
) -> Result<BotQueryPage, HomieErrorPayload> {
    state
        .runtime()
        .query_bots(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Opens a specialist Bot thread (`Some(bot_id)`) with live streaming or detaches (`None`).
#[tauri::command]
pub(crate) async fn homie_bot_open(
    state: State<'_, HomieAppState>,
    bot_id: Option<String>,
) -> Result<Option<BotThreadSnapshot>, HomieErrorPayload> {
    state
        .runtime()
        .open_bot(bot_id.as_deref())
        .await
        .map_err(|err| map_err(&err))
}

/// Paginates older persisted `Timeline::Bot(id)` history strictly before a cursor event ID.
#[tauri::command]
pub(crate) async fn homie_bot_load_history(
    state: State<'_, HomieAppState>,
    input: BotHistoryInput,
) -> Result<BotThreadSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .load_bot_history(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Spawns a new specialist Bot with optional project binding, multimodal parts, and auto-title.
#[tauri::command]
pub(crate) async fn homie_bot_spawn(
    state: State<'_, HomieAppState>,
    input: BotSpawnInput,
) -> Result<BotThreadSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .spawn_bot(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Delivers a multimodal asynchronous message directly to a specialist Bot (`bot.talk`).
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

/// Hot-patches a specialist Bot's profile, project binding, capability mounts, or model override.
#[tauri::command]
pub(crate) async fn homie_bot_patch(
    state: State<'_, HomieAppState>,
    input: BotPatchInput,
) -> Result<BotThreadSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .patch_bot(&input)
        .await
        .map_err(|err| map_err(&err))
}

/// Explicitly re-summarizes a specialist Bot's `name` and `role` via `ModelSlot::Utility`.
#[tauri::command]
pub(crate) async fn homie_bot_summarize_profile(
    state: State<'_, HomieAppState>,
    bot_id: String,
) -> Result<BotThreadSnapshot, HomieErrorPayload> {
    state
        .runtime()
        .summarize_bot_profile(&bot_id)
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

/// Lists online Bot-delegatable capability groups from `capability.list`.
#[tauri::command]
pub(crate) async fn homie_bot_capability_groups(
    state: State<'_, HomieAppState>,
) -> Result<Vec<BotCapabilityGroupItem>, HomieErrorPayload> {
    state
        .runtime()
        .list_bot_capability_groups()
        .await
        .map_err(|err| map_err(&err))
}
