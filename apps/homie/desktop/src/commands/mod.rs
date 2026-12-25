// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetrical 11-domain Tauri IPC command wrappers forwarding thinly to
//! [`o_machine_homie_core::HomieRuntime`].

pub(crate) mod avatar;
pub(crate) mod blob;
pub(crate) mod bot;
pub(crate) mod chat;
pub(crate) mod extension;
pub(crate) mod machine;
pub(crate) mod oracle;
pub(crate) mod settings;
pub(crate) mod telemetry;
pub(crate) mod window;
pub(crate) mod workspace;

use o_machine_homie_core::error::{HomieError, HomieErrorPayload};
use tauri::ipc::Invoke;

pub(crate) fn map_err(err: &HomieError) -> HomieErrorPayload {
    HomieErrorPayload::from(err)
}

/// Builds the complete Tauri IPC command handler matching `core::contract::ALL_IPC_COMMANDS` 1:1.
pub(crate) fn invoke_handler() -> impl Fn(Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        // Domain 1: machine
        machine::homie_machine_snapshot,
        machine::homie_machine_pair,
        machine::homie_machine_connect_direct,
        machine::homie_machine_select,
        machine::homie_machine_rename,
        machine::homie_machine_remove,
        machine::homie_machine_reconnect,
        machine::homie_machine_create_pairing_ticket,
        machine::homie_machine_list_pairing_tickets,
        machine::homie_machine_revoke_pairing_ticket,
        // Domain 2: chat
        chat::homie_chat_snapshot,
        chat::homie_interactive_answer,
        chat::homie_chat_send,
        chat::homie_chat_cancel,
        chat::homie_chat_load_history,
        chat::homie_chat_search,
        chat::homie_chat_attachments,
        chat::homie_chat_attachment_source,
        // Domain 3: bot
        bot::homie_bot_snapshot,
        bot::homie_bot_query,
        bot::homie_bot_open,
        bot::homie_bot_load_history,
        bot::homie_bot_spawn,
        bot::homie_bot_talk,
        bot::homie_bot_patch,
        bot::homie_bot_summarize_profile,
        bot::homie_bot_stop,
        bot::homie_bot_close,
        bot::homie_bot_capability_groups,
        // Domain 4: extension
        extension::homie_extension_snapshot,
        extension::homie_extension_refresh,
        extension::homie_extension_get,
        extension::homie_extension_toggle,
        extension::homie_extension_reload,
        extension::homie_extension_remove,
        extension::homie_extension_config_get,
        extension::homie_extension_config_patch,
        extension::homie_extension_config_test,
        extension::homie_extension_control_call,
        extension::homie_review_todo,
        extension::homie_confirm_todo,
        extension::homie_extension_oauth_start_loopback,
        extension::homie_extension_oauth_wait_loopback,
        extension::homie_extension_oauth_cancel_loopback,
        // Domain 5: workspace
        workspace::homie_workspace_snapshot,
        workspace::homie_workspace_configure,
        // Domain 6: avatar
        avatar::homie_avatar_snapshot,
        avatar::homie_avatar_interact,
        avatar::homie_avatar_dismiss_bubble,
        // Domain 7: settings
        settings::homie_settings_snapshot,
        settings::homie_settings_patch,
        // Domain 8: window
        window::homie_window_panel_state,
        window::homie_window_open_panel,
        window::homie_window_hide_panel,
        window::homie_window_toggle_panel,
        window::homie_window_set_panel_chat_active,
        window::homie_window_toggle_pet_dock,
        window::homie_window_pet_overlay_state,
        window::homie_window_set_pet_tray,
        window::homie_window_open_pet_composer,
        window::homie_window_pick_files,
        window::homie_window_pick_directory,
        window::homie_window_pick_pet_files,
        window::homie_window_clear_pet_attachments,
        window::homie_window_set_pet_bubble_folded,
        window::homie_window_hide_pet_satellite,
        window::homie_window_show_pet_menu,
        window::homie_window_track_drag,
        window::homie_window_stop_drag,
        window::homie_window_open_external_url,
        window::homie_window_reveal_path,
        // Domain 9: telemetry
        telemetry::homie_telemetry_overview,
        telemetry::homie_telemetry_report_client_error,
        // Domain 10: oracle
        oracle::homie_oracle_snapshot,
        oracle::homie_oracle_patch_defaults,
        oracle::homie_oracle_put_provider,
        oracle::homie_oracle_delete_provider,
        oracle::homie_oracle_reset_provider,
        oracle::homie_oracle_put_route,
        oracle::homie_oracle_delete_route,
        oracle::homie_oracle_reset_route,
        oracle::homie_oracle_catalog,
        oracle::homie_oracle_probe,
        // Domain 11: blob
        blob::homie_blob_upload_snapshot,
        blob::homie_blob_stage_uploads,
        blob::homie_blob_cancel_upload,
        blob::homie_blob_retry_upload,
        blob::homie_blob_read_text,
        blob::homie_blob_download,
        blob::homie_blob_open_native,
        blob::homie_blob_presign,
        blob::homie_blob_stage_history,
        blob::homie_blob_preview,
    ]
}
