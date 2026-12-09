// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for specialist background `Bot` roster inspection and control.

use o_machine_homie_core::contract::BotsSnapshot;
use o_machine_homie_core::error::HomieErrorPayload;
use tauri::State;

use crate::app::HomieAppState;
use crate::commands::map_err;

/// Returns the current [`BotsSnapshot`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_bots_get_snapshot(state: State<'_, HomieAppState>) -> BotsSnapshot {
    state.runtime().bots_snapshot()
}

/// Requests cancellation of a specialist Bot by identifier.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_bots_cancel(
    state: State<'_, HomieAppState>,
    bot_id: String,
) -> Result<(), HomieErrorPayload> {
    state
        .runtime()
        .cancel_bot(&bot_id)
        .map_err(|err| map_err(&err))
}
