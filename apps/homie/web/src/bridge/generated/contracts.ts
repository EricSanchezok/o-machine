// AUTO-GENERATED from apps/homie/core/src/contract/ via ts-rs 12.
// Do not edit manually. Regenerate with:
//   OMACHINE_HOMIE_UPDATE_BINDINGS=1 cargo test --manifest-path apps/homie/Cargo.toml -p o-machine-homie-core --test unit ts_bindings_parity

export type HomieErrorPayload = { 
/**
 * Stable machine-readable error code (`not_implemented`, `invalid_argument`, `store`, `sdk`).
 */
code: string, 
/**
 * Human-readable error diagnostic.
 */
message: string, };

export type ConnectionState = "unpaired" | "connected" | "reconnecting" | "offline";

export type AvatarPhase = "idle" | "sleepy" | "listening" | "thinking" | "speaking" | "proactive";

export type AvatarMood = "neutral" | "happy" | "curious" | "focused" | "concerned";

export type AvatarGaze = { 
/**
 * Horizontal offset (`-1.0` far left .. `1.0` far right).
 */
dx: number, 
/**
 * Vertical offset (`-1.0` far up .. `1.0` far down).
 */
dy: number, 
/**
 * Whether the pointer is near the companion body.
 */
isNear: boolean, };

export type AvatarBotStatus = "running" | "failed";

export type AvatarBotIndicator = { 
/**
 * Persistent Bot identifier.
 */
id: string, 
/**
 * Short display label.
 */
name: string, 
/**
 * Whether this Bot is currently running or recently failed.
 */
status: AvatarBotStatus, };

export type PetBubble = { 
/**
 * Monotonic bubble identifier used for `AnimatePresence` transitions.
 */
id: string, 
/**
 * Short human-readable text snippet.
 */
text: string, 
/**
 * Whether clicking the bubble opens the `panel` chat view.
 */
actionable: boolean, };

export type AvatarIntent = { 
/**
 * Current `oms` connection posture.
 */
connection: ConnectionState, 
/**
 * Current behavioral animation phase.
 */
phase: AvatarPhase, 
/**
 * Current subtle emotional tint.
 */
mood: AvatarMood, 
/**
 * Active background specialist Bots rendered as subtle ambient indicators.
 */
activeBots: Array<AvatarBotIndicator>, 
/**
 * Normalized cursor gaze vector.
 */
gaze: AvatarGaze, 
/**
 * Normalized audio amplitude (`0.0..=1.0`) reserved for voice/realtime mode.
 */
audioLevel: number, 
/**
 * Number of unread proactive/incoming channel messages.
 */
unreadCount: number, 
/**
 * Whether Do-Not-Disturb mode is enabled.
 */
dnd: boolean, 
/**
 * Optional non-activating speech bubble above Homie.
 */
bubble: PetBubble | null, };

export type AvatarInteraction = { "kind": "click" } | { "kind": "pet" } | { "kind": "poke" } | { "kind": "drop_files", 
/**
 * Absolute local file paths staged for upload.
 */
paths: Array<string>, };

export type ChatMessageRole = "user" | "assistant" | "system";

export type ChatPart = { "type": "text", 
/**
 * UTF-8 Markdown content.
 */
text: string, } | { "type": "attachment", 
/**
 * Content-addressed blob identifier.
 */
blob_id: string, 
/**
 * MIME content type.
 */
mime: string, 
/**
 * Optional filename label.
 */
name: string | null, 
/**
 * Optional short-lived presigned URL for native rendering.
 */
presigned_url: string | null, };

export type ChatMessage = { 
/**
 * Stable event or optimistic message key.
 */
id: string, 
/**
 * Message author role.
 */
role: ChatMessageRole, 
/**
 * Ordered content parts.
 */
parts: Array<ChatPart>, 
/**
 * Unix epoch timestamp in milliseconds.
 */
timestampMs: number, 
/**
 * `true` while awaiting `DataServerFrame::Ack`.
 */
pending: boolean, };

export type StreamPreview = { 
/**
 * Whether a Foreground turn is currently streaming.
 */
active: boolean, 
/**
 * Optional ephemeral reasoning summary snippet.
 */
reasoningText: string, 
/**
 * Optional ephemeral streamed text preview.
 */
textPreview: string, };

export type ChatSnapshot = { 
/**
 * Ordered user-visible channel messages.
 */
messages: Array<ChatMessage>, 
/**
 * Live ephemeral streaming telemetry.
 */
stream: StreamPreview, 
/**
 * Whether older messages remain available on `oms` for cursor pagination.
 */
hasMoreHistory: boolean, };

export type SendMessageInput = { 
/**
 * UTF-8 message body.
 */
text: string, 
/**
 * Optional local file paths to upload via `BlobsApi::upload`.
 */
attachmentPaths: Array<string>, 
/**
 * Send with `Priority::Urgent` (barge-in preemption) instead of default `Priority::High`.
 */
urgent: boolean, };

export type BotRunState = "idle" | "running" | "failed" | "cancelled" | "closed";

export type BotSummary = { 
/**
 * Persistent Bot identifier.
 */
id: string, 
/**
 * Human-readable Bot handle.
 */
name: string, 
/**
 * Optional brief responsibility summary.
 */
role: string | null, 
/**
 * Current lifecycle state.
 */
status: BotRunState, 
/**
 * Optional concise progress note from `BotRecord.status_note`.
 */
statusNote: string | null, 
/**
 * Last update timestamp in Unix epoch milliseconds.
 */
updatedAtMs: number, };

export type BotsSnapshot = { 
/**
 * Ordered Bot summaries (running first, then most recently updated).
 */
bots: Array<BotSummary>, 
/**
 * Count of currently running Bots.
 */
runningCount: number, };

export type ExtensionHealth = "running" | "needs_config" | "needs_dependencies" | "stopped" | "failed";

export type ExtensionItem = { 
/**
 * Local mount `ExtensionId`.
 */
id: string, 
/**
 * Global `PackageId` (e.g. `omachine/memory`).
 */
packageId: string, 
/**
 * Human-readable extension name.
 */
name: string, 
/**
 * Current health state.
 */
health: ExtensionHealth, 
/**
 * Semantic version string.
 */
version: string, };

export type LocalWorkspaceStatus = "disabled" | "starting" | "running" | "error";

export type LocalWorkspaceState = { 
/**
 * Whether the user has opted into local workspace execution.
 */
enabled: boolean, 
/**
 * Live sidecar lifecycle state.
 */
status: LocalWorkspaceStatus, 
/**
 * Dedicated `ExtensionId` (e.g. `ws-homie-mac`) when enabled.
 */
extensionId: string | null, 
/**
 * User-authorized root directory path confined by OS sandbox.
 */
rootDir: string | null, 
/**
 * Optional concise error diagnostic when `status == Error`.
 */
lastError: string | null, };

export type LocalWorkspaceToggleInput = { 
/**
 * Desired enabled state.
 */
enabled: boolean, 
/**
 * Optional authorized root directory path.
 */
rootDir: string | null, };

export type ExtensionsSnapshot = { 
/**
 * Homie's own optional bundled `oms-ext-workspace` sidecar state.
 */
localWorkspace: LocalWorkspaceState, 
/**
 * Cloud and external extensions discovered on the paired `oms` server.
 */
remoteExtensions: Array<ExtensionItem>, };

export type ThemeMode = "system" | "light" | "dark";

export type MachineSummary = { 
/**
 * Local profile alias.
 */
name: string, 
/**
 * Verified KERI `MachineId`.
 */
machineId: string, 
/**
 * Primary server endpoint URL.
 */
endpoint: string, 
/**
 * Bound `SourceId` for Homie on this server.
 */
sourceId: string, 
/**
 * Whether this server is the active connection target.
 */
active: boolean, };

export type WindowPreferences = { 
/**
 * Active UI theme mode.
 */
theme: ThemeMode, 
/**
 * Global wake hotkey accelerator (e.g. `Alt+Space`).
 */
wakeShortcut: string, 
/**
 * Keep the `pet` floating stage visible above other windows.
 */
petAlwaysOnTop: boolean, 
/**
 * Silence proactive speech bubbles and put Homie in sleepy mode.
 */
dnd: boolean, 
/**
 * Launch Homie automatically at OS login.
 */
launchAtLogin: boolean, };

export type SettingsSnapshot = { 
/**
 * Active desktop preferences.
 */
preferences: WindowPreferences, 
/**
 * Non-secret paired O-Machine server profiles.
 */
machines: Array<MachineSummary>, 
/**
 * Resolved local Homie data directory path (`~/.o-machine-homie`).
 */
dataDir: string, };

export type SettingsUpdateInput = { 
/**
 * Optional updated theme mode.
 */
theme: ThemeMode | null, 
/**
 * Optional updated global wake shortcut.
 */
wakeShortcut: string | null, 
/**
 * Optional updated always-on-top toggle.
 */
petAlwaysOnTop: boolean | null, 
/**
 * Optional updated Do-Not-Disturb toggle.
 */
dnd: boolean | null, 
/**
 * Optional updated launch-at-login toggle.
 */
launchAtLogin: boolean | null, };

export type PairInput = { 
/**
 * Pairing URI (`om://p/...`) or endpoint URL.
 */
pairingUri: string, 
/**
 * Optional human-readable device label (defaults to `Homie`).
 */
deviceLabel: string | null, };

