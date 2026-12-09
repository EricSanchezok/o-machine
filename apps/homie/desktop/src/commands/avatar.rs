// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IPC commands for Box 1 (`pet`) avatar intent snapshots and local interactions.

use o_machine_homie_core::contract::{
    AvatarIntent, AvatarInteraction, EVENT_AVATAR_INTENT_CHANGED,
};
use tauri::{AppHandle, Emitter as _, State};

use crate::app::HomieAppState;
use crate::windows;

/// Returns the current [`AvatarIntent`] snapshot.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_avatar_get_intent(state: State<'_, HomieAppState>) -> AvatarIntent {
    state.runtime().avatar_intent()
}

/// Handles a local physical interaction emitted by `AvatarView`.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn homie_avatar_interact(
    app: AppHandle,
    state: State<'_, HomieAppState>,
    interaction: AvatarInteraction,
) -> AvatarIntent {
    if matches!(
        interaction,
        AvatarInteraction::Click | AvatarInteraction::DropFiles { .. }
    ) {
        windows::focus_panel(&app);
    }
    let intent = state.runtime().handle_avatar_interaction(&interaction);
    let _ = app.emit(EVENT_AVATAR_INTENT_CHANGED, &intent);
    intent
}
