// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable DTOs, IPC identifiers, and reactive broadcast events shared across
//! `apps/homie/core`, `apps/homie/desktop`, and `apps/homie/web`.
//!
//! [`render_typescript_bindings`] deterministically generates `apps/homie/web/src/bridge/generated/`,
//! enforced by `tests/unit/ts_bindings_parity.rs` to eliminate Rust ↔ TypeScript drift.

pub mod avatar;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod ipc;
pub mod machine;
pub mod settings;
pub mod window;
pub mod workspace;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ts_rs::{Config, TS};

pub use avatar::{
    AvatarBotIndicator, AvatarBotStatus, AvatarCue, AvatarCueKind, AvatarGaze, AvatarIntent,
    AvatarInteraction, AvatarMood, AvatarPhase, PetBubble, PetDockSide, PetDockState,
};
pub use bot::{BotRunState, BotSummary, BotTalkInput, BotsSnapshot};
pub use chat::{
    ChatHistoryInput, ChatMessage, ChatMessageRole, ChatPart, ChatSearchInput, ChatSearchResult,
    ChatSnapshot, SendMessageInput, StagedAttachmentsEvent, StreamPreview,
};
pub use extension::{
    ControlActionItem, ControlServiceItem, ExtensionConfigPatchInput, ExtensionControlCallInput,
    ExtensionControlCallOutput, ExtensionHealth, ExtensionItem, ExtensionManagementKind,
    ExtensionSignalEmitInput, ExtensionSignalEvent, ExtensionsSnapshot, SignalDescriptor,
};
pub use ipc::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, CMD_AVATAR_DISMISS_BUBBLE, CMD_AVATAR_INTERACT,
    CMD_AVATAR_SNAPSHOT, CMD_BOT_CLOSE, CMD_BOT_SNAPSHOT, CMD_BOT_STOP, CMD_BOT_TALK,
    CMD_CHAT_CANCEL, CMD_CHAT_LOAD_HISTORY, CMD_CHAT_SEARCH, CMD_CHAT_SEND, CMD_CHAT_SNAPSHOT,
    CMD_EXTENSION_CONFIG_GET, CMD_EXTENSION_CONFIG_PATCH, CMD_EXTENSION_CONFIG_TEST,
    CMD_EXTENSION_CONTROL_CALL, CMD_EXTENSION_REFRESH, CMD_EXTENSION_SIGNAL_EMIT,
    CMD_EXTENSION_SNAPSHOT, CMD_MACHINE_CONNECT_DIRECT, CMD_MACHINE_PAIR, CMD_MACHINE_RECONNECT,
    CMD_MACHINE_REMOVE, CMD_MACHINE_SELECT, CMD_MACHINE_SNAPSHOT, CMD_SETTINGS_PATCH,
    CMD_SETTINGS_SNAPSHOT, CMD_WINDOW_HIDE_PANEL, CMD_WINDOW_OPEN_PANEL, CMD_WINDOW_SHOW_PET_MENU,
    CMD_WINDOW_STOP_DRAG, CMD_WINDOW_SYNC_PET_DOCK, CMD_WINDOW_TOGGLE_PET, CMD_WINDOW_TRACK_DRAG,
    CMD_WORKSPACE_CONFIGURE, CMD_WORKSPACE_SNAPSHOT, EVENT_AVATAR_CHANGED, EVENT_BOT_CHANGED,
    EVENT_CHAT_ATTACHMENTS_STAGED, EVENT_CHAT_CHANGED, EVENT_EXTENSION_CHANGED,
    EVENT_EXTENSION_SIGNAL, EVENT_MACHINE_CHANGED, EVENT_SETTINGS_CHANGED, EVENT_WORKSPACE_CHANGED,
};
pub use machine::{
    ConnectionState, DirectConnectInput, MachineSnapshot, MachineSummary, PairMachineInput,
};
pub use settings::{SettingsPatchInput, SettingsSnapshot, ThemeMode, WindowPreferences};
pub use window::WindowDragOutcome;
pub use workspace::{LocalWorkspaceState, LocalWorkspaceStatus, WorkspaceConfigureInput};

use crate::error::HomieErrorPayload;

/// Reactive domain event broadcast by `HomieRuntime::subscribe()` and forwarded 1:1 by
/// `apps/homie/desktop` to both webview windows.
#[derive(Debug, Clone)]
pub enum HomieEvent {
    /// Active machine profile or connectivity state changed.
    MachineChanged(MachineSnapshot),
    /// Channel timeline messages or live stream preview changed.
    ChatChanged(ChatSnapshot),
    /// Files dropped onto `pet` were staged into `panel`'s chat composer (Drop-to-Ask).
    ChatAttachmentsStaged(StagedAttachmentsEvent),
    /// Specialist Bot roster or status changed.
    BotChanged(BotsSnapshot),
    /// Remote extension catalog, control services, or signal catalog changed.
    ExtensionChanged(ExtensionsSnapshot),
    /// Live custom signal received from an extension (e.g. `memory.*`, `scheduler.*`, `todo.*`).
    ExtensionSignal(ExtensionSignalEvent),
    /// Homie's optional bundled `oms-ext-workspace` sidecar state changed.
    WorkspaceChanged(LocalWorkspaceState),
    /// Semantic [`AvatarIntent`] snapshot changed.
    AvatarChanged(AvatarIntent),
    /// Persisted desktop preferences changed.
    SettingsChanged(SettingsSnapshot),
}

impl HomieEvent {
    /// Canonical IPC event channel name (`homie://<domain>/<fact>`).
    #[inline]
    pub const fn ipc_name(&self) -> &'static str {
        match self {
            Self::MachineChanged(_) => EVENT_MACHINE_CHANGED,
            Self::ChatChanged(_) => EVENT_CHAT_CHANGED,
            Self::ChatAttachmentsStaged(_) => EVENT_CHAT_ATTACHMENTS_STAGED,
            Self::BotChanged(_) => EVENT_BOT_CHANGED,
            Self::ExtensionChanged(_) => EVENT_EXTENSION_CHANGED,
            Self::ExtensionSignal(_) => EVENT_EXTENSION_SIGNAL,
            Self::WorkspaceChanged(_) => EVENT_WORKSPACE_CHANGED,
            Self::AvatarChanged(_) => EVENT_AVATAR_CHANGED,
            Self::SettingsChanged(_) => EVENT_SETTINGS_CHANGED,
        }
    }
}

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

    // Domain 1: machine
    push_decl::<ConnectionState>(&mut out, cfg);
    push_decl::<MachineSummary>(&mut out, cfg);
    push_decl::<MachineSnapshot>(&mut out, cfg);
    push_decl::<PairMachineInput>(&mut out, cfg);
    push_decl::<DirectConnectInput>(&mut out, cfg);

    // Domain 2: chat
    push_decl::<ChatMessageRole>(&mut out, cfg);
    push_decl::<ChatPart>(&mut out, cfg);
    push_decl::<ChatMessage>(&mut out, cfg);
    push_decl::<StreamPreview>(&mut out, cfg);
    push_decl::<ChatSnapshot>(&mut out, cfg);
    push_decl::<SendMessageInput>(&mut out, cfg);
    push_decl::<ChatHistoryInput>(&mut out, cfg);
    push_decl::<ChatSearchInput>(&mut out, cfg);
    push_decl::<ChatSearchResult>(&mut out, cfg);
    push_decl::<StagedAttachmentsEvent>(&mut out, cfg);

    // Domain 3: bot
    push_decl::<BotRunState>(&mut out, cfg);
    push_decl::<BotSummary>(&mut out, cfg);
    push_decl::<BotsSnapshot>(&mut out, cfg);
    push_decl::<BotTalkInput>(&mut out, cfg);

    // Domain 4: extension
    push_decl::<ExtensionHealth>(&mut out, cfg);
    push_decl::<ExtensionManagementKind>(&mut out, cfg);
    push_decl::<ExtensionItem>(&mut out, cfg);
    push_decl::<ControlActionItem>(&mut out, cfg);
    push_decl::<ControlServiceItem>(&mut out, cfg);
    push_decl::<SignalDescriptor>(&mut out, cfg);
    push_decl::<ExtensionSignalEvent>(&mut out, cfg);
    push_decl::<ExtensionsSnapshot>(&mut out, cfg);
    push_decl::<ExtensionControlCallInput>(&mut out, cfg);
    push_decl::<ExtensionControlCallOutput>(&mut out, cfg);
    push_decl::<ExtensionConfigPatchInput>(&mut out, cfg);
    push_decl::<ExtensionSignalEmitInput>(&mut out, cfg);

    // Domain 5: workspace
    push_decl::<LocalWorkspaceStatus>(&mut out, cfg);
    push_decl::<LocalWorkspaceState>(&mut out, cfg);
    push_decl::<WorkspaceConfigureInput>(&mut out, cfg);

    // Domain 6: avatar
    push_decl::<AvatarPhase>(&mut out, cfg);
    push_decl::<AvatarMood>(&mut out, cfg);
    push_decl::<AvatarCueKind>(&mut out, cfg);
    push_decl::<AvatarCue>(&mut out, cfg);
    push_decl::<AvatarGaze>(&mut out, cfg);
    push_decl::<PetDockSide>(&mut out, cfg);
    push_decl::<PetDockState>(&mut out, cfg);
    push_decl::<AvatarBotStatus>(&mut out, cfg);
    push_decl::<AvatarBotIndicator>(&mut out, cfg);
    push_decl::<PetBubble>(&mut out, cfg);
    push_decl::<AvatarIntent>(&mut out, cfg);
    push_decl::<AvatarInteraction>(&mut out, cfg);

    // Domain 7: settings
    push_decl::<ThemeMode>(&mut out, cfg);
    push_decl::<WindowPreferences>(&mut out, cfg);
    push_decl::<SettingsSnapshot>(&mut out, cfg);
    push_decl::<SettingsPatchInput>(&mut out, cfg);

    // Domain 8: window
    push_decl::<WindowDragOutcome>(&mut out, cfg);

    out
}
