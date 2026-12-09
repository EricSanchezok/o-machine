// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical IPC command/event identifiers (`CMD_*` / `EVENT_*`) shared 1:1 between
//! `apps/homie/desktop` and `apps/homie/web`.

/// Fetch the current [`super::AvatarIntent`] snapshot for the `pet` window.
pub const CMD_AVATAR_GET_INTENT: &str = "homie_avatar_get_intent";
/// Forward a local avatar micro-interaction (pet, poke, click, drag) to `core`.
pub const CMD_AVATAR_INTERACT: &str = "homie_avatar_interact";

/// Fetch the current [`super::ChatSnapshot`] for the `panel` chat view.
pub const CMD_CHAT_GET_SNAPSHOT: &str = "homie_chat_get_snapshot";
/// Submit a new user message (`Priority::High` or `Urgent` barge-in).
pub const CMD_CHAT_SEND_MESSAGE: &str = "homie_chat_send_message";
/// Cancel the active Foreground turn on the paired O-Machine server.
pub const CMD_CHAT_CANCEL_TURN: &str = "homie_chat_cancel_turn";

/// Fetch the current [`super::BotsSnapshot`] of specialist background Bots.
pub const CMD_BOTS_GET_SNAPSHOT: &str = "homie_bots_get_snapshot";
/// Cancel a running specialist Bot by identifier.
pub const CMD_BOTS_CANCEL: &str = "homie_bots_cancel";

/// Fetch the current [`super::ExtensionsSnapshot`] (cloud extensions + local workspace state).
pub const CMD_EXTENSIONS_GET_SNAPSHOT: &str = "homie_extensions_get_snapshot";
/// Toggle or configure Homie's optional bundled `oms-ext-workspace` sidecar.
pub const CMD_WORKSPACE_SET_ENABLED: &str = "homie_workspace_set_enabled";

/// Fetch the current [`super::SettingsSnapshot`].
pub const CMD_SETTINGS_GET_SNAPSHOT: &str = "homie_settings_get_snapshot";
/// Update user-facing desktop preferences (theme, DND, hotkey, window toggles).
pub const CMD_SETTINGS_UPDATE: &str = "homie_settings_update";
/// Pair Homie with an O-Machine server using a pairing URI/ticket or direct endpoint.
pub const CMD_PAIR_MACHINE: &str = "homie_pair_machine";

/// Show or focus the `panel` companion window (optionally selecting a tab).
pub const CMD_WINDOW_OPEN_PANEL: &str = "homie_window_open_panel";
/// Hide the `panel` companion window back to background/tray.
pub const CMD_WINDOW_HIDE_PANEL: &str = "homie_window_hide_panel";

/// Pushed whenever [`super::AvatarIntent`] changes.
pub const EVENT_AVATAR_INTENT_CHANGED: &str = "homie://avatar-intent-changed";
/// Pushed whenever [`super::ChatSnapshot`] changes.
pub const EVENT_CHAT_CHANGED: &str = "homie://chat-changed";
/// Pushed whenever [`super::BotsSnapshot`] changes.
pub const EVENT_BOTS_CHANGED: &str = "homie://bots-changed";
/// Pushed whenever [`super::ExtensionsSnapshot`] changes.
pub const EVENT_EXTENSIONS_CHANGED: &str = "homie://extensions-changed";
/// Pushed whenever [`super::SettingsSnapshot`] changes.
pub const EVENT_SETTINGS_CHANGED: &str = "homie://settings-changed";

/// Complete ordered table of canonical IPC commands exported into TypeScript bindings.
pub const ALL_IPC_COMMANDS: &[(&str, &str)] = &[
    ("AVATAR_GET_INTENT", CMD_AVATAR_GET_INTENT),
    ("AVATAR_INTERACT", CMD_AVATAR_INTERACT),
    ("CHAT_GET_SNAPSHOT", CMD_CHAT_GET_SNAPSHOT),
    ("CHAT_SEND_MESSAGE", CMD_CHAT_SEND_MESSAGE),
    ("CHAT_CANCEL_TURN", CMD_CHAT_CANCEL_TURN),
    ("BOTS_GET_SNAPSHOT", CMD_BOTS_GET_SNAPSHOT),
    ("BOTS_CANCEL", CMD_BOTS_CANCEL),
    ("EXTENSIONS_GET_SNAPSHOT", CMD_EXTENSIONS_GET_SNAPSHOT),
    ("WORKSPACE_SET_ENABLED", CMD_WORKSPACE_SET_ENABLED),
    ("SETTINGS_GET_SNAPSHOT", CMD_SETTINGS_GET_SNAPSHOT),
    ("SETTINGS_UPDATE", CMD_SETTINGS_UPDATE),
    ("PAIR_MACHINE", CMD_PAIR_MACHINE),
    ("WINDOW_OPEN_PANEL", CMD_WINDOW_OPEN_PANEL),
    ("WINDOW_HIDE_PANEL", CMD_WINDOW_HIDE_PANEL),
];

/// Complete ordered table of canonical IPC events exported into TypeScript bindings.
pub const ALL_IPC_EVENTS: &[(&str, &str)] = &[
    ("AVATAR_INTENT_CHANGED", EVENT_AVATAR_INTENT_CHANGED),
    ("CHAT_CHANGED", EVENT_CHAT_CHANGED),
    ("BOTS_CHANGED", EVENT_BOTS_CHANGED),
    ("EXTENSIONS_CHANGED", EVENT_EXTENSIONS_CHANGED),
    ("SETTINGS_CHANGED", EVENT_SETTINGS_CHANGED),
];
