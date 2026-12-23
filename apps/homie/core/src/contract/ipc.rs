// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Symmetrical 11-domain IPC command and event identifiers (`CMD_<DOMAIN>_<VERB>` /
//! `EVENT_<DOMAIN>_<FACT>`) shared 1:1 between `apps/homie/desktop` and `apps/homie/web`.

// ---------------------------------------------------------------------------
// Domain 1: machine (pairing, direct connect, multi-machine selection)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::MachineSnapshot`].
pub const CMD_MACHINE_SNAPSHOT: &str = "homie_machine_snapshot";
/// Pair Homie with an O-Machine server via an `om://p/...` pairing URI.
pub const CMD_MACHINE_PAIR: &str = "homie_machine_pair";
/// Connect directly to an O-Machine server via endpoint URL and bearer token.
pub const CMD_MACHINE_CONNECT_DIRECT: &str = "homie_machine_connect_direct";
/// Switch the active paired O-Machine server profile.
pub const CMD_MACHINE_SELECT: &str = "homie_machine_select";
/// Update or clear the local display nickname for a paired O-Machine server profile.
pub const CMD_MACHINE_RENAME: &str = "homie_machine_rename";
/// Remove a paired O-Machine server profile and its local `0600` token.
pub const CMD_MACHINE_REMOVE: &str = "homie_machine_remove";
/// Force a clean reconnection to the active paired O-Machine server.
pub const CMD_MACHINE_RECONNECT: &str = "homie_machine_reconnect";
/// Mint a short-lived, single-use KERI pairing ticket (`pair.create`) with QR vector geometry.
pub const CMD_MACHINE_CREATE_PAIRING_TICKET: &str = "homie_machine_create_pairing_ticket";
/// List active unredeemed pairing tickets on the active server (`pair.list`).
pub const CMD_MACHINE_LIST_PAIRING_TICKETS: &str = "homie_machine_list_pairing_tickets";
/// Revoke an active unredeemed pairing ticket on the active server (`pair.revoke`).
pub const CMD_MACHINE_REVOKE_PAIRING_TICKET: &str = "homie_machine_revoke_pairing_ticket";

// ---------------------------------------------------------------------------
// Domain 2: chat (channel ledger, multimodal send, history, search, cancel)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::ChatSnapshot`].
pub const CMD_CHAT_SNAPSHOT: &str = "homie_chat_snapshot";
/// Submit a new user message (`Priority::High` or `Urgent` barge-in) with optional attachments.
pub const CMD_CHAT_SEND: &str = "homie_chat_send";
/// Cancel the active Foreground turn for Homie's channel.
pub const CMD_CHAT_CANCEL: &str = "homie_chat_cancel";
/// Paginate older persisted `Timeline::Channel` history strictly before a cursor event ID.
pub const CMD_CHAT_LOAD_HISTORY: &str = "homie_chat_load_history";
/// Search persisted `Timeline::Channel` messages via `event.search`.
pub const CMD_CHAT_SEARCH: &str = "homie_chat_search";
/// Open or update an interactive message on the active machine.
pub const CMD_INTERACTIVE_ANSWER: &str = "homie_interactive_answer";
/// Read one page of files in the active conversation.
pub const CMD_CHAT_ATTACHMENTS: &str = "homie_chat_attachments";
/// Resolve a library entry to its original message.
pub const CMD_CHAT_ATTACHMENT_SOURCE: &str = "homie_chat_attachment_source";

// ---------------------------------------------------------------------------
// Domain 3: bot (specialist Bot roster, threads, spawn, talk, patch, stop, close)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::BotsSnapshot`].
pub const CMD_BOT_SNAPSHOT: &str = "homie_bot_snapshot";
/// Query active or archived specialist Bots with optional keyword filtering (`bot.query`).
pub const CMD_BOT_QUERY: &str = "homie_bot_query";
/// Open a specialist Bot thread (`Some(bot_id)`) with live signal streaming, or detach (`None`).
pub const CMD_BOT_OPEN: &str = "homie_bot_open";
/// Paginate older persisted `Timeline::Bot(id)` history strictly before a cursor event ID.
pub const CMD_BOT_LOAD_HISTORY: &str = "homie_bot_load_history";
/// Spawn a specialist Bot with optional project binding, attachments, and background Utility auto-title.
pub const CMD_BOT_SPAWN: &str = "homie_bot_spawn";
/// Deliver an asynchronous multimodal message to a specialist Bot (`bot.talk`).
pub const CMD_BOT_TALK: &str = "homie_bot_talk";
/// Hot-patch a specialist Bot's profile, project binding, capability mounts, or model override (`bot.patch`).
pub const CMD_BOT_PATCH: &str = "homie_bot_patch";
/// Explicitly re-summarize a specialist Bot's `name` and `role` from recent conversation via `ModelSlot::Utility`.
pub const CMD_BOT_SUMMARIZE_PROFILE: &str = "homie_bot_summarize_profile";
/// Stop an actively running specialist Bot (`bot.stop`).
pub const CMD_BOT_STOP: &str = "homie_bot_stop";
/// Permanently close/archive a specialist Bot (`bot.close`).
pub const CMD_BOT_CLOSE: &str = "homie_bot_close";
/// List online Bot-delegatable capability groups from `capability.list`.
pub const CMD_BOT_CAPABILITY_GROUPS: &str = "homie_bot_capability_groups";

// ---------------------------------------------------------------------------
// Domain 4: extension (universal discovery, declarative config, RPC & signals)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::ExtensionsSnapshot`].
pub const CMD_EXTENSION_SNAPSHOT: &str = "homie_extension_snapshot";
/// Force refresh of `ext.list`, `control.list`, and `signal.list`.
pub const CMD_EXTENSION_REFRESH: &str = "homie_extension_refresh";
/// Inspect full manifest, permission boundary, contracts, and stderr tail (`ext.get`).
pub const CMD_EXTENSION_GET: &str = "homie_extension_get";
/// Enable or disable a supervised extension (`ext.enable` / `ext.disable`).
pub const CMD_EXTENSION_TOGGLE: &str = "homie_extension_toggle";
/// Restart an enabled supervised extension (`ext.reload`).
pub const CMD_EXTENSION_RELOAD: &str = "homie_extension_reload";
/// Uninstall a supervised extension (`ext.remove`).
pub const CMD_EXTENSION_REMOVE: &str = "homie_extension_remove";
/// Fetch an extension's declarative `[config]` schema and redacted state (`ext.config.get`).
pub const CMD_EXTENSION_CONFIG_GET: &str = "homie_extension_config_get";
/// Apply a delta patch to an extension's host-managed config (`ext.config.patch`).
pub const CMD_EXTENSION_CONFIG_PATCH: &str = "homie_extension_config_patch";
/// Run an extension's connectivity probe (`ext.config.test`).
pub const CMD_EXTENSION_CONFIG_TEST: &str = "homie_extension_config_test";
/// Invoke any live Control Plane `<namespace>.<action>` RPC (e.g. `memory.search`, `todo.list`).
pub const CMD_EXTENSION_CONTROL_CALL: &str = "homie_extension_control_call";
/// Resolve a single live task for confirmation.
pub const CMD_REVIEW_TODO: &str = "homie_review_todo";
/// Complete only the task the user just reviewed.
pub const CMD_CONFIRM_TODO: &str = "homie_confirm_todo";
/// Bind an ephemeral local `127.0.0.1` loopback listener for headless extension OAuth 2.1 PKCE.
pub const CMD_EXTENSION_OAUTH_START_LOOPBACK: &str = "homie_extension_oauth_start_loopback";
/// Await the single redirected callback URL captured by an active local loopback OAuth listener.
pub const CMD_EXTENSION_OAUTH_WAIT_LOOPBACK: &str = "homie_extension_oauth_wait_loopback";
/// Cancel and release an active local loopback OAuth listener immediately.
pub const CMD_EXTENSION_OAUTH_CANCEL_LOOPBACK: &str = "homie_extension_oauth_cancel_loopback";

// ---------------------------------------------------------------------------
// Domain 5: workspace (single-track opt-in bundled oms-ext-workspace sidecar)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::LocalWorkspaceState`].
pub const CMD_WORKSPACE_SNAPSHOT: &str = "homie_workspace_snapshot";
/// Enable, disable, or retarget Homie's optional bundled `oms-ext-workspace` sidecar.
pub const CMD_WORKSPACE_CONFIGURE: &str = "homie_workspace_configure";

// ---------------------------------------------------------------------------
// Domain 6: avatar (semantic companion state & local physical interactions)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::AvatarIntent`].
pub const CMD_AVATAR_SNAPSHOT: &str = "homie_avatar_snapshot";
/// Forward a local avatar micro-interaction (`poke`, `typing`).
pub const CMD_AVATAR_INTERACT: &str = "homie_avatar_interact";
/// Dismiss any active floating `PetBubble` and mark unread notifications seen.
pub const CMD_AVATAR_DISMISS_BUBBLE: &str = "homie_avatar_dismiss_bubble";

// ---------------------------------------------------------------------------
// Domain 7: settings (persisted desktop preferences)
// ---------------------------------------------------------------------------
/// Fetch the current [`super::SettingsSnapshot`].
pub const CMD_SETTINGS_SNAPSHOT: &str = "homie_settings_snapshot";
/// Apply and persist partial desktop preference updates.
pub const CMD_SETTINGS_PATCH: &str = "homie_settings_patch";

// ---------------------------------------------------------------------------
// Domain 8: window (OS-level Pet & Panel window focus/visibility)
// ---------------------------------------------------------------------------
/// Query the current visibility state of Box 2 (`panel`).
pub const CMD_WINDOW_PANEL_STATE: &str = "homie_window_panel_state";
/// Show and focus Box 2 (`panel`).
pub const CMD_WINDOW_OPEN_PANEL: &str = "homie_window_open_panel";
/// Hide Box 2 (`panel`) back to background/tray.
pub const CMD_WINDOW_HIDE_PANEL: &str = "homie_window_hide_panel";
/// Toggle Box 2 (`panel`) open or closed cleanly, returning its updated [`super::PanelWindowState`].
pub const CMD_WINDOW_TOGGLE_PANEL: &str = "homie_window_toggle_panel";
/// Report whether Box 2 (`panel`) is currently displaying the primary `chat` view so Pet suppresses
/// duplicate reply bubbles while keeping all live avatar animations active.
pub const CMD_WINDOW_SET_PANEL_CHAT_ACTIVE: &str = "homie_window_set_panel_chat_active";
/// Toggle Box 1 (`pet`) half-peek edge docking against the nearest horizontal monitor edge.
pub const CMD_WINDOW_TOGGLE_PET_DOCK: &str = "homie_window_toggle_pet_dock";
/// Query the current single-source [`super::PetOverlayState`] for `pet`, `pet-tray`, and `pet-bubble`.
pub const CMD_WINDOW_PET_OVERLAY_STATE: &str = "homie_window_pet_overlay_state";
/// Transition `pet-tray` (`closed` | `actions` | `composer`) anchored to Box 1 (`pet`).
pub const CMD_WINDOW_SET_PET_TRAY: &str = "homie_window_set_pet_tray";
/// Open `pet-tray` directly into `composer` mode, optionally appending staged file attachments.
pub const CMD_WINDOW_OPEN_PET_COMPOSER: &str = "homie_window_open_pet_composer";
/// Open a native OS file picker for Panel composers (`ChatView` / `BotsView`) and approve
/// selected local paths in Rust so attachment uploads can never read arbitrary unpicked files.
pub const CMD_WINDOW_PICK_FILES: &str = "homie_window_pick_files";
/// Open a native OS directory picker and approve the selected folder in Rust so settings updates
/// can never point `download_dir` at arbitrary unpicked or sensitive system paths.
pub const CMD_WINDOW_PICK_DIRECTORY: &str = "homie_window_pick_directory";
/// Open a native file picker for `PetMiniComposer` while suspending tray blur auto-close.
pub const CMD_WINDOW_PICK_PET_FILES: &str = "homie_window_pick_pet_files";
/// Remove one staged attachment path (`Some`) or clear all staged attachments (`None`).
pub const CMD_WINDOW_CLEAR_PET_ATTACHMENTS: &str = "homie_window_clear_pet_attachments";
/// Fold (`true`) or unfold (`false`) active bubbles between `pet-bubble` and Homie's unread badge.
pub const CMD_WINDOW_SET_PET_BUBBLE_FOLDED: &str = "homie_window_set_pet_bubble_folded";
/// Hide a companion satellite window (`tray` | `bubble`) once its exit animation finishes cleanly.
pub const CMD_WINDOW_HIDE_PET_SATELLITE: &str = "homie_window_hide_pet_satellite";
/// Open the native OS right-click context menu anchored to Box 1 (`pet`).
pub const CMD_WINDOW_SHOW_PET_MENU: &str = "homie_window_show_pet_menu";
/// Track a native OS-cursor window drag (and Pet click-vs-hold-vs-drag arbitration) until release.
pub const CMD_WINDOW_TRACK_DRAG: &str = "homie_window_track_drag";
/// Explicitly stop any active native OS-cursor window drag.
pub const CMD_WINDOW_STOP_DRAG: &str = "homie_window_stop_drag";
/// Open a validated external `http://` or `https://` URL in the user's default OS browser.
pub const CMD_WINDOW_OPEN_EXTERNAL_URL: &str = "homie_window_open_external_url";
/// Reveal a sandbox-validated file or folder inside the downloads, blob cache, or logs directories in the OS file manager.
pub const CMD_WINDOW_REVEAL_PATH: &str = "homie_window_reveal_path";

// ---------------------------------------------------------------------------
// Domain 9: telemetry (live OMS status gauges, usage curves & call ledger)
// ---------------------------------------------------------------------------
/// Fetch combined live OMS status, aggregated usage, recent calls, and metrics curve.
pub const CMD_TELEMETRY_OVERVIEW: &str = "homie_telemetry_overview";
/// Forward a rate-limited `WebView` uncaught error or `ErrorBoundary` crash into Homie's rolling log.
pub const CMD_TELEMETRY_REPORT_CLIENT_ERROR: &str = "homie_telemetry_report_client_error";

// ---------------------------------------------------------------------------
// Domain 10: oracle (default models, LLM providers, failover routes, catalog & probe)
// ---------------------------------------------------------------------------
/// Fetch default model slots, configured LLM providers, failover routes, and exposed models.
pub const CMD_ORACLE_SNAPSHOT: &str = "homie_oracle_snapshot";
/// Hot-patch kernel default model slots and reasoning effort (`config.patch`).
pub const CMD_ORACLE_PATCH_DEFAULTS: &str = "homie_oracle_patch_defaults";
/// Create or hot-update an LLM provider and encrypted vault API key (`oracle.provider.put`).
pub const CMD_ORACLE_PUT_PROVIDER: &str = "homie_oracle_put_provider";
/// Delete or tombstone a provider (`oracle.provider.delete`).
pub const CMD_ORACLE_DELETE_PROVIDER: &str = "homie_oracle_delete_provider";
/// Reset runtime provider overrides back to bootstrap baseline (`oracle.provider.reset`).
pub const CMD_ORACLE_RESET_PROVIDER: &str = "homie_oracle_reset_provider";
/// Create or hot-update a logical failover route alias (`oracle.route.put`).
pub const CMD_ORACLE_PUT_ROUTE: &str = "homie_oracle_put_route";
/// Delete or tombstone a logical failover route alias (`oracle.route.delete`).
pub const CMD_ORACLE_DELETE_ROUTE: &str = "homie_oracle_delete_route";
/// Reset runtime failover route overrides back to bootstrap baseline (`oracle.route.reset`).
pub const CMD_ORACLE_RESET_ROUTE: &str = "homie_oracle_reset_route";
/// Query known providers and models from the live `models.dev` catalog (`oracle.catalog.*`).
pub const CMD_ORACLE_CATALOG: &str = "homie_oracle_catalog";
/// Run a live connectivity probe against a saved route or unsaved draft provider (`oracle.probe`).
pub const CMD_ORACLE_PROBE: &str = "homie_oracle_probe";

// ---------------------------------------------------------------------------
// Domain 11: blob (staged upload compression/progress, preview, download & native open)
// ---------------------------------------------------------------------------
/// Fetch all currently tracked staged attachment uploads (`Vec<BlobUploadItem>`).
pub const CMD_BLOB_UPLOAD_SNAPSHOT: &str = "homie_blob_upload_snapshot";
/// Register approved local files for immediate background compression and streaming upload.
pub const CMD_BLOB_STAGE_UPLOADS: &str = "homie_blob_stage_uploads";
/// Cancel an in-flight or staged attachment upload and remove it from the staging table.
pub const CMD_BLOB_CANCEL_UPLOAD: &str = "homie_blob_cancel_upload";
/// Retry a failed staged attachment upload in place, preserving its `upload_id`.
pub const CMD_BLOB_RETRY_UPLOAD: &str = "homie_blob_retry_upload";
/// Fetch a bounded UTF-8 text preview slice for a content-addressed blob (`GET /v1/blobs/{id}`).
pub const CMD_BLOB_READ_TEXT: &str = "homie_blob_read_text";
/// Download a content-addressed blob directly into the configured downloads directory (`~/Downloads`).
pub const CMD_BLOB_DOWNLOAD: &str = "homie_blob_download";
/// Cache a content-addressed blob locally with its real extension and open it in the default OS app.
pub const CMD_BLOB_OPEN_NATIVE: &str = "homie_blob_open_native";
/// Mint (or refresh) a short-lived inline presigned download URL for any content-addressed server blob.
pub const CMD_BLOB_PRESIGN: &str = "homie_blob_presign";
/// Place a verified history reference in the active draft.
pub const CMD_BLOB_STAGE_HISTORY: &str = "homie_blob_stage_history";
/// Issue a session-only URL for one bounded image size.
pub const CMD_BLOB_PREVIEW: &str = "homie_blob_preview";

// ---------------------------------------------------------------------------
// Pushed events (1:1 per domain + live custom extension signal stream)
// Tauri v2 EventName permits only `[A-Za-z0-9:/_-]` (never `.`), so every
// canonical channel uses `homie://<domain>/<fact>`.
// ---------------------------------------------------------------------------
/// Pushed whenever [`super::MachineSnapshot`] changes.
pub const EVENT_MACHINE_CHANGED: &str = "homie://machine/changed";
/// Pushed whenever [`super::ChatSnapshot`] changes.
pub const EVENT_CHAT_CHANGED: &str = "homie://chat/changed";
/// Pushed whenever [`super::BotsSnapshot`] changes.
pub const EVENT_BOT_CHANGED: &str = "homie://bot/changed";
/// Pushed whenever the currently opened [`super::BotThreadSnapshot`] changes (history, stream, or detail).
pub const EVENT_BOT_THREAD_CHANGED: &str = "homie://bot/thread_changed";
/// Pushed whenever [`super::ExtensionsSnapshot`] changes.
pub const EVENT_EXTENSION_CHANGED: &str = "homie://extension/changed";
/// Pushed live whenever any extension emits a `Signal::Custom` on `WS /v1/signal`.
pub const EVENT_EXTENSION_SIGNAL: &str = "homie://extension/signal";
/// Pushed whenever [`super::LocalWorkspaceState`] changes.
pub const EVENT_WORKSPACE_CHANGED: &str = "homie://workspace/changed";
/// Pushed whenever [`super::AvatarIntent`] changes.
pub const EVENT_AVATAR_CHANGED: &str = "homie://avatar/changed";
/// Pushed at up to 20Hz strictly to `pet` whenever global cursor [`super::AvatarGaze`] changes.
pub const EVENT_AVATAR_GAZE_CHANGED: &str = "homie://avatar/gaze";
/// Pushed whenever [`super::SettingsSnapshot`] changes.
pub const EVENT_SETTINGS_CHANGED: &str = "homie://settings/changed";
/// Pushed live while Box 1 (`pet`) is being dragged for 60fps lift tilt & magnetic edge preview.
pub const EVENT_WINDOW_PET_DRAG: &str = "homie://window/pet_drag";
/// Pushed to `pet`, `pet-tray`, and `pet-bubble` whenever [`super::PetOverlayState`] changes.
pub const EVENT_WINDOW_PET_OVERLAY: &str = "homie://window/pet_overlay";
/// Pushed whenever Box 2 (`panel`)'s visibility (`open: true | false`) changes via Pet UI, OS chrome, or shortcuts.
pub const EVENT_WINDOW_PANEL_STATE: &str = "homie://window/panel_state";
/// Pushed whenever remote default models, providers, or failover routes change (`Signal::RuntimeChanged`).
pub const EVENT_ORACLE_CHANGED: &str = "homie://oracle/changed";
/// Pushed whenever staged composer attachment upload progress, readiness, or cancellation changes.
pub const EVENT_BLOB_UPLOADS_CHANGED: &str = "homie://blob/uploads_changed";

/// Complete ordered table of canonical IPC commands exported into TypeScript bindings.
pub const ALL_IPC_COMMANDS: &[(&str, &str)] = &[
    ("MACHINE_SNAPSHOT", CMD_MACHINE_SNAPSHOT),
    ("MACHINE_PAIR", CMD_MACHINE_PAIR),
    ("MACHINE_CONNECT_DIRECT", CMD_MACHINE_CONNECT_DIRECT),
    ("MACHINE_SELECT", CMD_MACHINE_SELECT),
    ("MACHINE_RENAME", CMD_MACHINE_RENAME),
    ("MACHINE_REMOVE", CMD_MACHINE_REMOVE),
    ("MACHINE_RECONNECT", CMD_MACHINE_RECONNECT),
    (
        "MACHINE_CREATE_PAIRING_TICKET",
        CMD_MACHINE_CREATE_PAIRING_TICKET,
    ),
    (
        "MACHINE_LIST_PAIRING_TICKETS",
        CMD_MACHINE_LIST_PAIRING_TICKETS,
    ),
    (
        "MACHINE_REVOKE_PAIRING_TICKET",
        CMD_MACHINE_REVOKE_PAIRING_TICKET,
    ),
    ("CHAT_SNAPSHOT", CMD_CHAT_SNAPSHOT),
    ("CHAT_SEND", CMD_CHAT_SEND),
    ("CHAT_CANCEL", CMD_CHAT_CANCEL),
    ("CHAT_LOAD_HISTORY", CMD_CHAT_LOAD_HISTORY),
    ("CHAT_SEARCH", CMD_CHAT_SEARCH),
    ("INTERACTIVE_ANSWER", CMD_INTERACTIVE_ANSWER),
    ("CHAT_ATTACHMENTS", CMD_CHAT_ATTACHMENTS),
    ("CHAT_ATTACHMENT_SOURCE", CMD_CHAT_ATTACHMENT_SOURCE),
    ("BOT_SNAPSHOT", CMD_BOT_SNAPSHOT),
    ("BOT_QUERY", CMD_BOT_QUERY),
    ("BOT_OPEN", CMD_BOT_OPEN),
    ("BOT_LOAD_HISTORY", CMD_BOT_LOAD_HISTORY),
    ("BOT_SPAWN", CMD_BOT_SPAWN),
    ("BOT_TALK", CMD_BOT_TALK),
    ("BOT_PATCH", CMD_BOT_PATCH),
    ("BOT_SUMMARIZE_PROFILE", CMD_BOT_SUMMARIZE_PROFILE),
    ("BOT_STOP", CMD_BOT_STOP),
    ("BOT_CLOSE", CMD_BOT_CLOSE),
    ("BOT_CAPABILITY_GROUPS", CMD_BOT_CAPABILITY_GROUPS),
    ("EXTENSION_SNAPSHOT", CMD_EXTENSION_SNAPSHOT),
    ("EXTENSION_REFRESH", CMD_EXTENSION_REFRESH),
    ("EXTENSION_GET", CMD_EXTENSION_GET),
    ("EXTENSION_TOGGLE", CMD_EXTENSION_TOGGLE),
    ("EXTENSION_RELOAD", CMD_EXTENSION_RELOAD),
    ("EXTENSION_REMOVE", CMD_EXTENSION_REMOVE),
    ("EXTENSION_CONFIG_GET", CMD_EXTENSION_CONFIG_GET),
    ("EXTENSION_CONFIG_PATCH", CMD_EXTENSION_CONFIG_PATCH),
    ("EXTENSION_CONFIG_TEST", CMD_EXTENSION_CONFIG_TEST),
    ("EXTENSION_CONTROL_CALL", CMD_EXTENSION_CONTROL_CALL),
    ("REVIEW_TODO", CMD_REVIEW_TODO),
    ("CONFIRM_TODO", CMD_CONFIRM_TODO),
    (
        "EXTENSION_OAUTH_START_LOOPBACK",
        CMD_EXTENSION_OAUTH_START_LOOPBACK,
    ),
    (
        "EXTENSION_OAUTH_WAIT_LOOPBACK",
        CMD_EXTENSION_OAUTH_WAIT_LOOPBACK,
    ),
    (
        "EXTENSION_OAUTH_CANCEL_LOOPBACK",
        CMD_EXTENSION_OAUTH_CANCEL_LOOPBACK,
    ),
    ("WORKSPACE_SNAPSHOT", CMD_WORKSPACE_SNAPSHOT),
    ("WORKSPACE_CONFIGURE", CMD_WORKSPACE_CONFIGURE),
    ("AVATAR_SNAPSHOT", CMD_AVATAR_SNAPSHOT),
    ("AVATAR_INTERACT", CMD_AVATAR_INTERACT),
    ("AVATAR_DISMISS_BUBBLE", CMD_AVATAR_DISMISS_BUBBLE),
    ("SETTINGS_SNAPSHOT", CMD_SETTINGS_SNAPSHOT),
    ("SETTINGS_PATCH", CMD_SETTINGS_PATCH),
    ("WINDOW_PANEL_STATE", CMD_WINDOW_PANEL_STATE),
    ("WINDOW_OPEN_PANEL", CMD_WINDOW_OPEN_PANEL),
    ("WINDOW_HIDE_PANEL", CMD_WINDOW_HIDE_PANEL),
    ("WINDOW_TOGGLE_PANEL", CMD_WINDOW_TOGGLE_PANEL),
    (
        "WINDOW_SET_PANEL_CHAT_ACTIVE",
        CMD_WINDOW_SET_PANEL_CHAT_ACTIVE,
    ),
    ("WINDOW_TOGGLE_PET_DOCK", CMD_WINDOW_TOGGLE_PET_DOCK),
    ("WINDOW_PET_OVERLAY_STATE", CMD_WINDOW_PET_OVERLAY_STATE),
    ("WINDOW_SET_PET_TRAY", CMD_WINDOW_SET_PET_TRAY),
    ("WINDOW_OPEN_PET_COMPOSER", CMD_WINDOW_OPEN_PET_COMPOSER),
    ("WINDOW_PICK_FILES", CMD_WINDOW_PICK_FILES),
    ("WINDOW_PICK_DIRECTORY", CMD_WINDOW_PICK_DIRECTORY),
    ("WINDOW_PICK_PET_FILES", CMD_WINDOW_PICK_PET_FILES),
    (
        "WINDOW_CLEAR_PET_ATTACHMENTS",
        CMD_WINDOW_CLEAR_PET_ATTACHMENTS,
    ),
    (
        "WINDOW_SET_PET_BUBBLE_FOLDED",
        CMD_WINDOW_SET_PET_BUBBLE_FOLDED,
    ),
    ("WINDOW_HIDE_PET_SATELLITE", CMD_WINDOW_HIDE_PET_SATELLITE),
    ("WINDOW_SHOW_PET_MENU", CMD_WINDOW_SHOW_PET_MENU),
    ("WINDOW_TRACK_DRAG", CMD_WINDOW_TRACK_DRAG),
    ("WINDOW_STOP_DRAG", CMD_WINDOW_STOP_DRAG),
    ("WINDOW_OPEN_EXTERNAL_URL", CMD_WINDOW_OPEN_EXTERNAL_URL),
    ("WINDOW_REVEAL_PATH", CMD_WINDOW_REVEAL_PATH),
    ("TELEMETRY_OVERVIEW", CMD_TELEMETRY_OVERVIEW),
    (
        "TELEMETRY_REPORT_CLIENT_ERROR",
        CMD_TELEMETRY_REPORT_CLIENT_ERROR,
    ),
    ("ORACLE_SNAPSHOT", CMD_ORACLE_SNAPSHOT),
    ("ORACLE_PATCH_DEFAULTS", CMD_ORACLE_PATCH_DEFAULTS),
    ("ORACLE_PUT_PROVIDER", CMD_ORACLE_PUT_PROVIDER),
    ("ORACLE_DELETE_PROVIDER", CMD_ORACLE_DELETE_PROVIDER),
    ("ORACLE_RESET_PROVIDER", CMD_ORACLE_RESET_PROVIDER),
    ("ORACLE_PUT_ROUTE", CMD_ORACLE_PUT_ROUTE),
    ("ORACLE_DELETE_ROUTE", CMD_ORACLE_DELETE_ROUTE),
    ("ORACLE_RESET_ROUTE", CMD_ORACLE_RESET_ROUTE),
    ("ORACLE_CATALOG", CMD_ORACLE_CATALOG),
    ("ORACLE_PROBE", CMD_ORACLE_PROBE),
    ("BLOB_UPLOAD_SNAPSHOT", CMD_BLOB_UPLOAD_SNAPSHOT),
    ("BLOB_STAGE_UPLOADS", CMD_BLOB_STAGE_UPLOADS),
    ("BLOB_CANCEL_UPLOAD", CMD_BLOB_CANCEL_UPLOAD),
    ("BLOB_RETRY_UPLOAD", CMD_BLOB_RETRY_UPLOAD),
    ("BLOB_READ_TEXT", CMD_BLOB_READ_TEXT),
    ("BLOB_DOWNLOAD", CMD_BLOB_DOWNLOAD),
    ("BLOB_OPEN_NATIVE", CMD_BLOB_OPEN_NATIVE),
    ("BLOB_PRESIGN", CMD_BLOB_PRESIGN),
    ("BLOB_STAGE_HISTORY", CMD_BLOB_STAGE_HISTORY),
    ("BLOB_PREVIEW", CMD_BLOB_PREVIEW),
];

/// Complete ordered table of canonical IPC events exported into TypeScript bindings.
pub const ALL_IPC_EVENTS: &[(&str, &str)] = &[
    ("MACHINE_CHANGED", EVENT_MACHINE_CHANGED),
    ("CHAT_CHANGED", EVENT_CHAT_CHANGED),
    ("BOT_CHANGED", EVENT_BOT_CHANGED),
    ("BOT_THREAD_CHANGED", EVENT_BOT_THREAD_CHANGED),
    ("EXTENSION_CHANGED", EVENT_EXTENSION_CHANGED),
    ("EXTENSION_SIGNAL", EVENT_EXTENSION_SIGNAL),
    ("WORKSPACE_CHANGED", EVENT_WORKSPACE_CHANGED),
    ("AVATAR_CHANGED", EVENT_AVATAR_CHANGED),
    ("AVATAR_GAZE_CHANGED", EVENT_AVATAR_GAZE_CHANGED),
    ("SETTINGS_CHANGED", EVENT_SETTINGS_CHANGED),
    ("WINDOW_PET_DRAG", EVENT_WINDOW_PET_DRAG),
    ("WINDOW_PET_OVERLAY", EVENT_WINDOW_PET_OVERLAY),
    ("WINDOW_PANEL_STATE", EVENT_WINDOW_PANEL_STATE),
    ("ORACLE_CHANGED", EVENT_ORACLE_CHANGED),
    ("BLOB_UPLOADS_CHANGED", EVENT_BLOB_UPLOADS_CHANGED),
];
