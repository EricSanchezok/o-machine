// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Domain 6 (`avatar`): semantic companion intent and local physical interactions.

use o_machine_homie_core::contract::{AvatarIntent, AvatarInteraction};
use tauri::State;

use crate::app::HomieAppState;

/// Returns the current [`AvatarIntent`] snapshot.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_avatar_snapshot(state: State<'_, HomieAppState>) -> AvatarIntent {
    state.runtime().avatar_snapshot()
}

/// Handles a local physical interaction (`poke` or `typing`) emitted by `PetSurface` / `ChatComposer`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_avatar_interact(
    state: State<'_, HomieAppState>,
    interaction: AvatarInteraction,
) -> AvatarIntent {
    state.runtime().interact_avatar(&interaction)
}

/// Dismisses any active floating `PetBubble` and marks unread notifications seen.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_avatar_dismiss_bubble(state: State<'_, HomieAppState>) -> AvatarIntent {
    state.runtime().dismiss_bubble()
}
