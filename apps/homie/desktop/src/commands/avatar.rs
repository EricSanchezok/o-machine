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
pub(crate) fn homie_avatar_snapshot(state: State<'_, HomieAppState>) -> AvatarIntent {
    state.runtime().avatar_snapshot()
}

/// Handles a local physical interaction (`poke` or `typing`) emitted by `PetSurface` / `ChatComposer`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_avatar_interact(
    state: State<'_, HomieAppState>,
    input: AvatarInteraction,
) -> AvatarIntent {
    state.runtime().interact_avatar(&input)
}

/// Dismisses either a single floating speech card (`Some(bubble_id)`) or the entire unread stack
/// (`None`), returning the updated [`AvatarIntent`].
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn homie_avatar_dismiss_bubble(
    state: State<'_, HomieAppState>,
    bubble_id: Option<String>,
) -> AvatarIntent {
    state.runtime().dismiss_bubble(bubble_id.as_deref())
}
