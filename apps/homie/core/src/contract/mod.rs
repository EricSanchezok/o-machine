// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure serializable DTOs, IPC identifiers, and reactive broadcast events shared across
//! `apps/homie/core`, `apps/homie/desktop`, and `apps/homie/web`.
//!
//! [`render_typescript_bindings`] deterministically generates `apps/homie/web/src/bridge/generated/`,
//! enforced by `tests/unit/ts_bindings_parity.rs` to eliminate Rust ↔ TypeScript drift.

pub mod attachments;
pub mod avatar;
pub mod blob;
pub mod bot;
pub mod chat;
pub mod extension;
pub mod ipc;
pub mod machine;
pub mod oracle;
pub mod settings;
pub mod telemetry;
pub mod window;
pub mod workspace;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ts_rs::{Config, TS};

pub use attachments::{
    AttachmentPage, AttachmentQuery, AttachmentReference, ConversationAttachment,
};
pub use avatar::{
    AvatarBotIndicator, AvatarBotStatus, AvatarCue, AvatarCueKind, AvatarGaze, AvatarIntent,
    AvatarInteraction, AvatarMood, AvatarPhase, MAX_PET_BUBBLES, PetBubble, PetDockSide,
    PetDockState,
};
pub use blob::{
    BlobDownloadInput, BlobDownloadOutput, BlobOpenNativeInput, BlobOpenNativeOutput,
    BlobPresignInput, BlobPresignOutput, BlobPreviewInput, BlobReadTextInput, BlobReadTextOutput,
    BlobStageUploadsInput, BlobUploadItem, BlobUploadStage, DEFAULT_BLOB_TEXT_PREVIEW_MAX_BYTES,
    MAX_BLOB_TEXT_PREVIEW_BYTES, PreviewSize,
};
pub use bot::{
    BotCapabilityGroupItem, BotDetail, BotHistoryInput, BotMountedScope, BotPatchInput,
    BotProcessBlock, BotProcessItem, BotProjectRef, BotQueryInput, BotQueryPage, BotRunState,
    BotSpawnInput, BotSummary, BotTalkInput, BotThreadMessage, BotThreadSnapshot, BotToolCall,
    BotToolStatus, BotUsageSummary, BotsSnapshot,
};
pub use chat::{
    ChatActivity, ChatDeliveryState, ChatHistoryInput, ChatMessage, ChatMessageRole, ChatPart,
    ChatPresenceKind, ChatSearchInput, ChatSearchResult, ChatSnapshot, MessageOrigin,
    MessageOriginKind, SendMessageInput,
};
pub use extension::{
    ControlActionItem, ControlServiceItem, ExtensionConfigPatchInput, ExtensionControlCallInput,
    ExtensionControlCallOutput, ExtensionHealth, ExtensionItem, ExtensionManagementKind,
    ExtensionSignalEvent, ExtensionToggleInput, ExtensionsSnapshot, OAuthLoopbackCallback,
    OAuthLoopbackStart, SignalDescriptor,
};
pub use ipc::{
    ALL_IPC_COMMANDS, ALL_IPC_EVENTS, CMD_AVATAR_DISMISS_BUBBLE, CMD_AVATAR_INTERACT,
    CMD_AVATAR_SNAPSHOT, CMD_BLOB_CANCEL_UPLOAD, CMD_BLOB_DOWNLOAD, CMD_BLOB_OPEN_NATIVE,
    CMD_BLOB_PRESIGN, CMD_BLOB_PREVIEW, CMD_BLOB_READ_TEXT, CMD_BLOB_RETRY_UPLOAD,
    CMD_BLOB_STAGE_HISTORY, CMD_BLOB_STAGE_UPLOADS, CMD_BLOB_UPLOAD_SNAPSHOT,
    CMD_BOT_CAPABILITY_GROUPS, CMD_BOT_CLOSE, CMD_BOT_LOAD_HISTORY, CMD_BOT_OPEN, CMD_BOT_PATCH,
    CMD_BOT_QUERY, CMD_BOT_SNAPSHOT, CMD_BOT_SPAWN, CMD_BOT_STOP, CMD_BOT_SUMMARIZE_PROFILE,
    CMD_BOT_TALK, CMD_CHAT_ATTACHMENT_SOURCE, CMD_CHAT_ATTACHMENTS, CMD_CHAT_CANCEL,
    CMD_CHAT_LOAD_HISTORY, CMD_CHAT_SEARCH, CMD_CHAT_SEND, CMD_CHAT_SNAPSHOT, CMD_CONFIRM_TODO,
    CMD_EXTENSION_CONFIG_GET, CMD_EXTENSION_CONFIG_PATCH, CMD_EXTENSION_CONFIG_TEST,
    CMD_EXTENSION_CONTROL_CALL, CMD_EXTENSION_GET, CMD_EXTENSION_OAUTH_CANCEL_LOOPBACK,
    CMD_EXTENSION_OAUTH_START_LOOPBACK, CMD_EXTENSION_OAUTH_WAIT_LOOPBACK, CMD_EXTENSION_REFRESH,
    CMD_EXTENSION_RELOAD, CMD_EXTENSION_REMOVE, CMD_EXTENSION_SNAPSHOT, CMD_EXTENSION_TOGGLE,
    CMD_INTERACTIVE_ANSWER, CMD_MACHINE_CONNECT_DIRECT, CMD_MACHINE_CREATE_PAIRING_TICKET,
    CMD_MACHINE_LIST_PAIRING_TICKETS, CMD_MACHINE_PAIR, CMD_MACHINE_RECONNECT, CMD_MACHINE_REMOVE,
    CMD_MACHINE_RENAME, CMD_MACHINE_REVOKE_PAIRING_TICKET, CMD_MACHINE_SELECT,
    CMD_MACHINE_SNAPSHOT, CMD_ORACLE_CATALOG, CMD_ORACLE_DELETE_PROVIDER, CMD_ORACLE_DELETE_ROUTE,
    CMD_ORACLE_PATCH_DEFAULTS, CMD_ORACLE_PROBE, CMD_ORACLE_PUT_PROVIDER, CMD_ORACLE_PUT_ROUTE,
    CMD_ORACLE_RESET_PROVIDER, CMD_ORACLE_RESET_ROUTE, CMD_ORACLE_SNAPSHOT, CMD_REVIEW_TODO,
    CMD_SETTINGS_PATCH, CMD_SETTINGS_SNAPSHOT, CMD_TELEMETRY_OVERVIEW,
    CMD_TELEMETRY_REPORT_CLIENT_ERROR, CMD_WINDOW_CLEAR_PET_ATTACHMENTS, CMD_WINDOW_HIDE_PANEL,
    CMD_WINDOW_HIDE_PET_SATELLITE, CMD_WINDOW_OPEN_EXTERNAL_URL, CMD_WINDOW_OPEN_PANEL,
    CMD_WINDOW_OPEN_PET_COMPOSER, CMD_WINDOW_PANEL_STATE, CMD_WINDOW_PET_OVERLAY_STATE,
    CMD_WINDOW_PICK_DIRECTORY, CMD_WINDOW_PICK_FILES, CMD_WINDOW_PICK_PET_FILES,
    CMD_WINDOW_REVEAL_PATH, CMD_WINDOW_SET_PET_BUBBLE_FOLDED, CMD_WINDOW_SET_PET_TRAY,
    CMD_WINDOW_SHOW_PET_MENU, CMD_WINDOW_STOP_DRAG, CMD_WINDOW_TOGGLE_PANEL,
    CMD_WINDOW_TOGGLE_PET_DOCK, CMD_WINDOW_TRACK_DRAG, CMD_WORKSPACE_CONFIGURE,
    CMD_WORKSPACE_SNAPSHOT, EVENT_AVATAR_CHANGED, EVENT_AVATAR_GAZE_CHANGED,
    EVENT_BLOB_UPLOADS_CHANGED, EVENT_BOT_CHANGED, EVENT_BOT_THREAD_CHANGED, EVENT_CHAT_CHANGED,
    EVENT_EXTENSION_CHANGED, EVENT_EXTENSION_SIGNAL, EVENT_MACHINE_CHANGED, EVENT_ORACLE_CHANGED,
    EVENT_SETTINGS_CHANGED, EVENT_WINDOW_PANEL_STATE, EVENT_WINDOW_PET_DRAG,
    EVENT_WINDOW_PET_OVERLAY, EVENT_WORKSPACE_CHANGED,
};
pub use machine::{
    ConnectionState, CreatePairingTicketInput, DEFAULT_PAIRING_TICKET_TTL_SECS, DirectConnectInput,
    DirectPairingCode, IssuedPairingTicket, MAX_PAIRING_TICKET_TTL_SECS,
    MIN_PAIRING_TICKET_TTL_SECS, MachineConnectionTransport, MachinePlaneAccess, MachineSnapshot,
    MachineSummary, PairMachineInput, PairingAccessPreset, PendingPairingTicket,
    RenameMachineInput,
};
pub use oracle::{
    OracleAvailableModel, OracleCatalogModel, OracleCatalogProvider, OracleCatalogQueryInput,
    OracleCatalogSnapshot, OracleDefaultsPatchInput, OracleEffortOverridePatch,
    OracleModelDefaults, OracleModelOverridePatch, OracleOrigin, OracleProbeInput,
    OracleProbeReport, OracleProviderItem, OracleProviderPutInput, OracleReasoningEffort,
    OracleRouteItem, OracleRoutePutInput, OracleRouteTarget, OracleSnapshot, OracleWireProtocol,
};
pub use settings::{
    DEFAULT_AVATAR_ROUNDNESS, DEFAULT_AVATAR_SIZE, DEFAULT_AVATAR_SKIN, DEFAULT_PANEL_SKIN,
    HomiePreferences, MAX_AVATAR_SIZE, MIN_AVATAR_SIZE, SettingsPatchInput, SettingsSnapshot,
    ThemeMode,
};
pub use telemetry::{
    ClientErrorReportInput, TelemetryOverview, TelemetryOverviewInput, TelemetrySeriesPoint,
    TelemetryStatusGauges, TelemetryUsageItem, TelemetryUsageTotals, TelemetryWindow,
};
pub use window::{
    DesktopWorkArea, PET_AVATAR_HEIGHT_PAD_PT, PET_AVATAR_WIDTH_PAD_PT, PET_BUBBLE_HEIGHT_PT,
    PET_BUBBLE_WIDTH_PT, PET_TRAY_HEIGHT_PT, PET_TRAY_WIDTH_PT, PanelWindowState, PetBodyRect,
    PetBubblePlacement, PetDragFeedback, PetOverlayAlign, PetOverlayState, PetSatelliteKind,
    PetSatellitePlacement, PetTrayMode, PetTrayPlacement, WindowDragOutcome,
    WindowPickDirectoryInput, pet_tight_size_pt,
};
pub use workspace::{LocalWorkspaceState, LocalWorkspaceStatus, WorkspaceConfigureInput};

use crate::error::HomieErrorPayload;

/// Reactive domain event broadcast by `HomieRuntime::subscribe()` and forwarded 1:1 by
/// `apps/homie/desktop` to all webview windows.
#[derive(Debug, Clone)]
pub enum HomieEvent {
    /// Active machine profile or connectivity state changed.
    MachineChanged(MachineSnapshot),
    /// Channel timeline messages or live stream preview changed.
    ChatChanged(ChatSnapshot),
    /// Specialist Bot roster or status changed.
    BotChanged(BotsSnapshot),
    /// Currently opened specialist Bot thread history, live stream, or detail changed.
    BotThreadChanged(Option<Box<BotThreadSnapshot>>),
    /// Remote extension catalog, control services, or signal catalog changed.
    ExtensionChanged(ExtensionsSnapshot),
    /// Live custom signal received from an extension (e.g. `memory.*`, `scheduler.*`, `todo.*`).
    ExtensionSignal(ExtensionSignalEvent),
    /// Homie's optional bundled `oms-ext-workspace` sidecar state changed.
    WorkspaceChanged(LocalWorkspaceState),
    /// Semantic [`AvatarIntent`] snapshot changed.
    AvatarChanged(AvatarIntent),
    /// High-frequency global pointer [`AvatarGaze`] vector changed (routed strictly to `pet`).
    AvatarGazeChanged(AvatarGaze),
    /// Persisted desktop preferences changed.
    SettingsChanged(SettingsSnapshot),
    /// Remote default models, providers, or failover routes changed.
    OracleChanged(OracleSnapshot),
    /// Staged composer attachment upload state or byte progress changed.
    BlobUploadsChanged(Vec<BlobUploadItem>),
}

impl HomieEvent {
    /// Canonical IPC event channel name (`homie://<domain>/<fact>`).
    #[inline]
    pub const fn ipc_name(&self) -> &'static str {
        match self {
            Self::MachineChanged(_) => EVENT_MACHINE_CHANGED,
            Self::ChatChanged(_) => EVENT_CHAT_CHANGED,
            Self::BotChanged(_) => EVENT_BOT_CHANGED,
            Self::BotThreadChanged(_) => EVENT_BOT_THREAD_CHANGED,
            Self::ExtensionChanged(_) => EVENT_EXTENSION_CHANGED,
            Self::ExtensionSignal(_) => EVENT_EXTENSION_SIGNAL,
            Self::WorkspaceChanged(_) => EVENT_WORKSPACE_CHANGED,
            Self::AvatarChanged(_) => EVENT_AVATAR_CHANGED,
            Self::AvatarGazeChanged(_) => EVENT_AVATAR_GAZE_CHANGED,
            Self::SettingsChanged(_) => EVENT_SETTINGS_CHANGED,
            Self::OracleChanged(_) => EVENT_ORACLE_CHANGED,
            Self::BlobUploadsChanged(_) => EVENT_BLOB_UPLOADS_CHANGED,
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
    for (idx, line) in decl.trim().lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line.trim_end());
    }
    out.push_str("\n\n");
}

fn render_contracts_ts(cfg: &Config) -> String {
    let mut out = String::from(GENERATED_HEADER);

    // Error contract
    push_decl::<HomieErrorPayload>(&mut out, cfg);

    // Domain 1: machine
    push_decl::<ConnectionState>(&mut out, cfg);
    push_decl::<MachineConnectionTransport>(&mut out, cfg);
    push_decl::<MachinePlaneAccess>(&mut out, cfg);
    push_decl::<MachineSummary>(&mut out, cfg);
    push_decl::<MachineSnapshot>(&mut out, cfg);
    push_decl::<PairMachineInput>(&mut out, cfg);
    push_decl::<DirectConnectInput>(&mut out, cfg);
    push_decl::<RenameMachineInput>(&mut out, cfg);
    push_decl::<PairingAccessPreset>(&mut out, cfg);
    push_decl::<CreatePairingTicketInput>(&mut out, cfg);
    push_decl::<DirectPairingCode>(&mut out, cfg);
    push_decl::<IssuedPairingTicket>(&mut out, cfg);
    push_decl::<PendingPairingTicket>(&mut out, cfg);

    // Domain 2: chat
    push_decl::<ChatMessageRole>(&mut out, cfg);
    push_decl::<MessageOriginKind>(&mut out, cfg);
    push_decl::<MessageOrigin>(&mut out, cfg);
    push_decl::<ChatPart>(&mut out, cfg);
    push_decl::<ChatDeliveryState>(&mut out, cfg);
    push_decl::<ChatPresenceKind>(&mut out, cfg);
    push_decl::<ChatActivity>(&mut out, cfg);
    push_decl::<ChatMessage>(&mut out, cfg);
    push_decl::<ChatSnapshot>(&mut out, cfg);
    push_decl::<SendMessageInput>(&mut out, cfg);
    push_decl::<ChatHistoryInput>(&mut out, cfg);
    push_decl::<ChatSearchInput>(&mut out, cfg);
    push_decl::<ChatSearchResult>(&mut out, cfg);
    push_decl::<AttachmentQuery>(&mut out, cfg);
    push_decl::<AttachmentReference>(&mut out, cfg);
    push_decl::<ConversationAttachment>(&mut out, cfg);
    push_decl::<AttachmentPage>(&mut out, cfg);

    // Domain 3: bot
    push_bot_contracts(&mut out, cfg);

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
    push_decl::<ExtensionToggleInput>(&mut out, cfg);
    push_decl::<OAuthLoopbackStart>(&mut out, cfg);
    push_decl::<OAuthLoopbackCallback>(&mut out, cfg);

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
    push_decl::<HomiePreferences>(&mut out, cfg);
    push_decl::<SettingsSnapshot>(&mut out, cfg);
    push_decl::<SettingsPatchInput>(&mut out, cfg);

    // Domain 8: window
    push_decl::<WindowPickDirectoryInput>(&mut out, cfg);
    push_decl::<WindowDragOutcome>(&mut out, cfg);
    push_decl::<PetDragFeedback>(&mut out, cfg);
    push_decl::<PanelWindowState>(&mut out, cfg);
    push_decl::<PetTrayMode>(&mut out, cfg);
    push_decl::<PetOverlayAlign>(&mut out, cfg);
    push_decl::<PetTrayPlacement>(&mut out, cfg);
    push_decl::<PetBubblePlacement>(&mut out, cfg);
    push_decl::<PetSatelliteKind>(&mut out, cfg);
    push_decl::<PetOverlayState>(&mut out, cfg);

    // Domain 9: telemetry
    push_decl::<TelemetryWindow>(&mut out, cfg);
    push_decl::<TelemetryOverviewInput>(&mut out, cfg);
    push_decl::<TelemetryStatusGauges>(&mut out, cfg);
    push_decl::<TelemetryUsageTotals>(&mut out, cfg);
    push_decl::<TelemetryUsageItem>(&mut out, cfg);
    push_decl::<TelemetrySeriesPoint>(&mut out, cfg);
    push_decl::<TelemetryOverview>(&mut out, cfg);
    push_decl::<ClientErrorReportInput>(&mut out, cfg);

    // Domain 10: oracle
    push_oracle_contracts(&mut out, cfg);

    // Domain 11: blob
    push_decl::<PreviewSize>(&mut out, cfg);
    push_decl::<BlobPreviewInput>(&mut out, cfg);
    push_decl::<BlobUploadStage>(&mut out, cfg);
    push_decl::<BlobUploadItem>(&mut out, cfg);
    push_decl::<BlobStageUploadsInput>(&mut out, cfg);
    push_decl::<BlobReadTextInput>(&mut out, cfg);
    push_decl::<BlobReadTextOutput>(&mut out, cfg);
    push_decl::<BlobDownloadInput>(&mut out, cfg);
    push_decl::<BlobDownloadOutput>(&mut out, cfg);
    push_decl::<BlobOpenNativeInput>(&mut out, cfg);
    push_decl::<BlobOpenNativeOutput>(&mut out, cfg);
    push_decl::<BlobPresignInput>(&mut out, cfg);
    push_decl::<BlobPresignOutput>(&mut out, cfg);

    out
}

fn push_bot_contracts(out: &mut String, cfg: &Config) {
    push_decl::<BotRunState>(out, cfg);
    push_decl::<BotToolStatus>(out, cfg);
    push_decl::<BotToolCall>(out, cfg);
    push_decl::<BotProcessItem>(out, cfg);
    push_decl::<BotProcessBlock>(out, cfg);
    push_decl::<BotProjectRef>(out, cfg);
    push_decl::<BotMountedScope>(out, cfg);
    push_decl::<BotUsageSummary>(out, cfg);
    push_decl::<BotSummary>(out, cfg);
    push_decl::<BotDetail>(out, cfg);
    push_decl::<BotThreadMessage>(out, cfg);
    push_decl::<BotThreadSnapshot>(out, cfg);
    push_decl::<BotsSnapshot>(out, cfg);
    push_decl::<BotCapabilityGroupItem>(out, cfg);
    push_decl::<BotQueryInput>(out, cfg);
    push_decl::<BotQueryPage>(out, cfg);
    push_decl::<BotHistoryInput>(out, cfg);
    push_decl::<BotSpawnInput>(out, cfg);
    push_decl::<BotTalkInput>(out, cfg);
    push_decl::<BotPatchInput>(out, cfg);
}

fn push_oracle_contracts(out: &mut String, cfg: &Config) {
    push_decl::<OracleWireProtocol>(out, cfg);
    push_decl::<OracleOrigin>(out, cfg);
    push_decl::<OracleReasoningEffort>(out, cfg);
    push_decl::<OracleModelDefaults>(out, cfg);
    push_decl::<OracleAvailableModel>(out, cfg);
    push_decl::<OracleProviderItem>(out, cfg);
    push_decl::<OracleRouteTarget>(out, cfg);
    push_decl::<OracleRouteItem>(out, cfg);
    push_decl::<OracleSnapshot>(out, cfg);
    push_decl::<OracleModelOverridePatch>(out, cfg);
    push_decl::<OracleEffortOverridePatch>(out, cfg);
    push_decl::<OracleDefaultsPatchInput>(out, cfg);
    push_decl::<OracleProviderPutInput>(out, cfg);
    push_decl::<OracleRoutePutInput>(out, cfg);
    push_decl::<OracleCatalogQueryInput>(out, cfg);
    push_decl::<OracleCatalogProvider>(out, cfg);
    push_decl::<OracleCatalogModel>(out, cfg);
    push_decl::<OracleCatalogSnapshot>(out, cfg);
    push_decl::<OracleProbeInput>(out, cfg);
    push_decl::<OracleProbeReport>(out, cfg);
}
