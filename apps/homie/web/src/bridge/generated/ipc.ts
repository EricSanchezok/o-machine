// AUTO-GENERATED from apps/homie/core/src/contract/ via ts-rs 12.
// Do not edit manually. Regenerate with:
//   OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

export const HOMIE_COMMANDS = {
  MACHINE_SNAPSHOT: 'homie_machine_snapshot',
  MACHINE_PAIR: 'homie_machine_pair',
  MACHINE_CONNECT_DIRECT: 'homie_machine_connect_direct',
  MACHINE_SELECT: 'homie_machine_select',
  MACHINE_REMOVE: 'homie_machine_remove',
  MACHINE_RECONNECT: 'homie_machine_reconnect',
  CHAT_SNAPSHOT: 'homie_chat_snapshot',
  CHAT_SEND: 'homie_chat_send',
  CHAT_CANCEL: 'homie_chat_cancel',
  CHAT_LOAD_HISTORY: 'homie_chat_load_history',
  CHAT_SEARCH: 'homie_chat_search',
  BOT_SNAPSHOT: 'homie_bot_snapshot',
  BOT_TALK: 'homie_bot_talk',
  BOT_STOP: 'homie_bot_stop',
  BOT_CLOSE: 'homie_bot_close',
  EXTENSION_SNAPSHOT: 'homie_extension_snapshot',
  EXTENSION_REFRESH: 'homie_extension_refresh',
  EXTENSION_CONFIG_GET: 'homie_extension_config_get',
  EXTENSION_CONFIG_PATCH: 'homie_extension_config_patch',
  EXTENSION_CONFIG_TEST: 'homie_extension_config_test',
  EXTENSION_CONTROL_CALL: 'homie_extension_control_call',
  EXTENSION_SIGNAL_EMIT: 'homie_extension_signal_emit',
  WORKSPACE_SNAPSHOT: 'homie_workspace_snapshot',
  WORKSPACE_CONFIGURE: 'homie_workspace_configure',
  AVATAR_SNAPSHOT: 'homie_avatar_snapshot',
  AVATAR_INTERACT: 'homie_avatar_interact',
  AVATAR_DISMISS_BUBBLE: 'homie_avatar_dismiss_bubble',
  SETTINGS_SNAPSHOT: 'homie_settings_snapshot',
  SETTINGS_PATCH: 'homie_settings_patch',
  WINDOW_PANEL_STATE: 'homie_window_panel_state',
  WINDOW_OPEN_PANEL: 'homie_window_open_panel',
  WINDOW_HIDE_PANEL: 'homie_window_hide_panel',
  WINDOW_TOGGLE_PANEL: 'homie_window_toggle_panel',
  WINDOW_TOGGLE_PET: 'homie_window_toggle_pet',
  WINDOW_TOGGLE_PET_DOCK: 'homie_window_toggle_pet_dock',
  WINDOW_SHOW_PET_MENU: 'homie_window_show_pet_menu',
  WINDOW_TRACK_DRAG: 'homie_window_track_drag',
  WINDOW_STOP_DRAG: 'homie_window_stop_drag',
} as const;

export type HomieCommandName = (typeof HOMIE_COMMANDS)[keyof typeof HOMIE_COMMANDS];

export const HOMIE_EVENTS = {
  MACHINE_CHANGED: 'homie://machine/changed',
  CHAT_CHANGED: 'homie://chat/changed',
  BOT_CHANGED: 'homie://bot/changed',
  EXTENSION_CHANGED: 'homie://extension/changed',
  EXTENSION_SIGNAL: 'homie://extension/signal',
  WORKSPACE_CHANGED: 'homie://workspace/changed',
  AVATAR_CHANGED: 'homie://avatar/changed',
  SETTINGS_CHANGED: 'homie://settings/changed',
  WINDOW_PET_DRAG: 'homie://window/pet_drag',
  WINDOW_PET_SUMMON: 'homie://window/pet_summon',
  WINDOW_PANEL_STATE: 'homie://window/panel_state',
} as const;

export type HomieEventName = (typeof HOMIE_EVENTS)[keyof typeof HOMIE_EVENTS];
