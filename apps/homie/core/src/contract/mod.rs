// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable DTOs and IPC identifiers shared between `apps/homie/core`,
//! `apps/homie/desktop`, and `apps/homie/web`.
//!
//! [`render_typescript_bindings`] deterministically generates the TypeScript files stored under
//! `apps/homie/web/src/bridge/generated/`, enforced in unit tests to prevent Rust ↔ TS drift.

pub mod avatar;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod ipc;
pub mod settings;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ts_rs::{Config, TS};

pub use avatar::{
    AvatarBotIndicator, AvatarBotStatus, AvatarGaze, AvatarIntent, AvatarInteraction, AvatarMood,
    AvatarPhase, ConnectionState, PetBubble,
};
pub use bot::{BotRunState, BotSummary, BotsSnapshot};
pub use chat::{
    ChatMessage, ChatMessageRole, ChatPart, ChatSnapshot, SendMessageInput, StreamPreview,
};
pub use extension::{
    ExtensionHealth, ExtensionItem, ExtensionsSnapshot, LocalWorkspaceState, LocalWorkspaceStatus,
    LocalWorkspaceToggleInput,
};
pub use ipc::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, CMD_AVATAR_GET_INTENT, CMD_AVATAR_INTERACT, CMD_BOTS_CANCEL,
    CMD_BOTS_GET_SNAPSHOT, CMD_CHAT_CANCEL_TURN, CMD_CHAT_GET_SNAPSHOT, CMD_CHAT_SEND_MESSAGE,
    CMD_EXTENSIONS_GET_SNAPSHOT, CMD_PAIR_MACHINE, CMD_SETTINGS_GET_SNAPSHOT, CMD_SETTINGS_UPDATE,
    CMD_WINDOW_HIDE_PANEL, CMD_WINDOW_OPEN_PANEL, CMD_WORKSPACE_SET_ENABLED,
    EVENT_AVATAR_INTENT_CHANGED, EVENT_BOTS_CHANGED, EVENT_CHAT_CHANGED, EVENT_EXTENSIONS_CHANGED,
    EVENT_SETTINGS_CHANGED,
};
pub use settings::{
    MachineSummary, PairInput, SettingsSnapshot, SettingsUpdateInput, ThemeMode, WindowPreferences,
};

use crate::error::HomieErrorPayload;

const GENERATED_HEADER: &str = "// AUTO-GENERATED from apps/homie/core/src/contract/ via ts-rs 12.\n\
     // Do not edit manually. Regenerate with:\n\
     //   OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity\n\n";

/// Renders every canonical TypeScript contract file (`filename -> UTF-8 contents`) deterministically.
pub fn render_typescript_bindings() -> BTreeMap<String, String> {
    let cfg = Config::default();
    let mut files = BTreeMap::new();

    files.insert("ipc.ts".to_owned(), render_ipc_ts());
    files.insert("contracts.ts".to_owned(), render_contracts_ts(&cfg));
    files.insert(
        "index.ts".to_owned(),
        format!("{GENERATED_HEADER}export * from './contracts';\nexport * from './ipc';\n"),
    );

    files
}

fn render_ipc_ts() -> String {
    let mut out = String::from(GENERATED_HEADER);
    out.push_str("export const HOMIE_COMMANDS = {\n");
    for (key, value) in ALL_IPC_COMMANDS {
        let _ = writeln!(out, "  {key}: '{value}',");
    }
    out.push_str("} as const;\n\nexport type HomieCommandName = (typeof HOMIE_COMMANDS)[keyof typeof HOMIE_COMMANDS];\n\n");
    out.push_str("export const HOMIE_EVENTS = {\n");
    for (key, value) in ALL_IPC_EVENTS {
        let _ = writeln!(out, "  {key}: '{value}',");
    }
    out.push_str("} as const;\n\nexport type HomieEventName = (typeof HOMIE_EVENTS)[keyof typeof HOMIE_EVENTS];\n");
    out
}

fn push_decl<T: TS>(out: &mut String, cfg: &Config) {
    let decl = T::decl(cfg);
    if !decl.starts_with("export ") {
        out.push_str("export ");
    }
    out.push_str(decl.trim());
    out.push_str("\n\n");
}

fn render_contracts_ts(cfg: &Config) -> String {
    let mut out = String::from(GENERATED_HEADER);

    // Error contract
    push_decl::<HomieErrorPayload>(&mut out, cfg);

    // Avatar contracts
    push_decl::<ConnectionState>(&mut out, cfg);
    push_decl::<AvatarPhase>(&mut out, cfg);
    push_decl::<AvatarMood>(&mut out, cfg);
    push_decl::<AvatarGaze>(&mut out, cfg);
    push_decl::<AvatarBotStatus>(&mut out, cfg);
    push_decl::<AvatarBotIndicator>(&mut out, cfg);
    push_decl::<PetBubble>(&mut out, cfg);
    push_decl::<AvatarIntent>(&mut out, cfg);
    push_decl::<AvatarInteraction>(&mut out, cfg);

    // Chat contracts
    push_decl::<ChatMessageRole>(&mut out, cfg);
    push_decl::<ChatPart>(&mut out, cfg);
    push_decl::<ChatMessage>(&mut out, cfg);
    push_decl::<StreamPreview>(&mut out, cfg);
    push_decl::<ChatSnapshot>(&mut out, cfg);
    push_decl::<SendMessageInput>(&mut out, cfg);

    // Bot contracts
    push_decl::<BotRunState>(&mut out, cfg);
    push_decl::<BotSummary>(&mut out, cfg);
    push_decl::<BotsSnapshot>(&mut out, cfg);

    // Extension & local workspace contracts
    push_decl::<ExtensionHealth>(&mut out, cfg);
    push_decl::<ExtensionItem>(&mut out, cfg);
    push_decl::<LocalWorkspaceStatus>(&mut out, cfg);
    push_decl::<LocalWorkspaceState>(&mut out, cfg);
    push_decl::<LocalWorkspaceToggleInput>(&mut out, cfg);
    push_decl::<ExtensionsSnapshot>(&mut out, cfg);

    // Settings & pairing contracts
    push_decl::<ThemeMode>(&mut out, cfg);
    push_decl::<MachineSummary>(&mut out, cfg);
    push_decl::<WindowPreferences>(&mut out, cfg);
    push_decl::<SettingsSnapshot>(&mut out, cfg);
    push_decl::<SettingsUpdateInput>(&mut out, cfg);
    push_decl::<PairInput>(&mut out, cfg);

    out
}
