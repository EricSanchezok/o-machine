// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Domain-sliced Tauri IPC command wrappers forwarding thinly to [`o_machine_homie_core::HomieRuntime`].

pub mod avatar;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod settings;
pub mod workspace;

use o_machine_homie_core::error::{HomieError, HomieErrorPayload};
use tauri::ipc::Invoke;

pub(crate) fn map_err(err: &HomieError) -> HomieErrorPayload {
    HomieErrorPayload::from(err)
}

/// Builds the complete Tauri IPC command handler matching `core::contract::ALL_IPC_COMMANDS` 1:1.
pub fn invoke_handler() -> impl Fn(Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        avatar::homie_avatar_get_intent,
        avatar::homie_avatar_interact,
        chat::homie_chat_get_snapshot,
        chat::homie_chat_send_message,
        chat::homie_chat_cancel_turn,
        bot::homie_bots_get_snapshot,
        bot::homie_bots_cancel,
        extension::homie_extensions_get_snapshot,
        workspace::homie_workspace_set_enabled,
        settings::homie_settings_get_snapshot,
        settings::homie_settings_update,
        settings::homie_pair_machine,
        settings::homie_window_open_panel,
        settings::homie_window_hide_panel,
    ]
}
