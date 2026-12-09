// AUTO-GENERATED from apps/homie/core/src/contract/ via ts-rs 12.
// Do not edit manually. Regenerate with:
//   OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

export const HOMIE_COMMANDS = {
  AVATAR_GET_INTENT: 'homie_avatar_get_intent',
  AVATAR_INTERACT: 'homie_avatar_interact',
  CHAT_GET_SNAPSHOT: 'homie_chat_get_snapshot',
  CHAT_SEND_MESSAGE: 'homie_chat_send_message',
  CHAT_CANCEL_TURN: 'homie_chat_cancel_turn',
  BOTS_GET_SNAPSHOT: 'homie_bots_get_snapshot',
  BOTS_CANCEL: 'homie_bots_cancel',
  EXTENSIONS_GET_SNAPSHOT: 'homie_extensions_get_snapshot',
  WORKSPACE_SET_ENABLED: 'homie_workspace_set_enabled',
  SETTINGS_GET_SNAPSHOT: 'homie_settings_get_snapshot',
  SETTINGS_UPDATE: 'homie_settings_update',
  PAIR_MACHINE: 'homie_pair_machine',
  WINDOW_OPEN_PANEL: 'homie_window_open_panel',
  WINDOW_HIDE_PANEL: 'homie_window_hide_panel',
} as const;

export type HomieCommandName = (typeof HOMIE_COMMANDS)[keyof typeof HOMIE_COMMANDS];

export const HOMIE_EVENTS = {
  AVATAR_INTENT_CHANGED: 'homie://avatar-intent-changed',
  CHAT_CHANGED: 'homie://chat-changed',
  BOTS_CHANGED: 'homie://bots-changed',
  EXTENSIONS_CHANGED: 'homie://extensions-changed',
  SETTINGS_CHANGED: 'homie://settings-changed',
} as const;

export type HomieEventName = (typeof HOMIE_EVENTS)[keyof typeof HOMIE_EVENTS];
