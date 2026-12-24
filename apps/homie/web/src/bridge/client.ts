import type {
  AnswerRequest,
  AnswerView,
  TodoReview,
  TodoTarget,
} from '@o-machine/interactive-answers';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  DEFAULT_AVATAR,
  DEFAULT_BOTS,
  DEFAULT_CHAT,
  DEFAULT_EXTENSIONS,
  DEFAULT_MACHINE,
  DEFAULT_ORACLE,
  DEFAULT_PET_OVERLAY,
  DEFAULT_SETTINGS,
  DEFAULT_TELEMETRY_OVERVIEW,
  DEFAULT_WORKSPACE,
} from '@/bridge/defaults';
import {
  type AttachmentPage,
  type AttachmentQuery,
  type AttachmentReference,
  type AvatarIntent,
  type AvatarInteraction,
  type BlobDownloadInput,
  type BlobDownloadOutput,
  type BlobOpenNativeInput,
  type BlobOpenNativeOutput,
  type BlobPresignInput,
  type BlobPresignOutput,
  type BlobPreviewInput,
  type BlobReadTextInput,
  type BlobReadTextOutput,
  type BlobStageUploadsInput,
  type BlobUploadItem,
  type BotCapabilityGroupItem,
  type BotHistoryInput,
  type BotPatchInput,
  type BotQueryInput,
  type BotQueryPage,
  type BotSpawnInput,
  type BotsSnapshot,
  type BotTalkInput,
  type BotThreadSnapshot,
  type ChatHistoryInput,
  type ChatMessage,
  type ChatSearchInput,
  type ChatSearchResult,
  type ChatSnapshot,
  type ClientErrorReportInput,
  type CreatePairingTicketInput,
  type DirectConnectInput,
  type ExtensionConfigPatchInput,
  type ExtensionControlCallInput,
  type ExtensionControlCallOutput,
  type ExtensionsSnapshot,
  type ExtensionToggleInput,
  HOMIE_COMMANDS,
  HOMIE_EVENTS,
  type HomieEventName,
  type IssuedPairingTicket,
  type LocalWorkspaceState,
  type MachineSnapshot,
  type OAuthLoopbackCallback,
  type OAuthLoopbackStart,
  type OracleCatalogQueryInput,
  type OracleCatalogSnapshot,
  type OracleDefaultsPatchInput,
  type OracleProbeInput,
  type OracleProbeReport,
  type OracleProviderPutInput,
  type OracleRoutePutInput,
  type OracleSnapshot,
  type PairMachineInput,
  type PanelWindowState,
  type PendingPairingTicket,
  type PetOverlayState,
  type PetSatelliteKind,
  type PetTrayMode,
  type RenameMachineInput,
  type SendMessageInput,
  type SettingsPatchInput,
  type SettingsSnapshot,
  type TelemetryOverview,
  type TelemetryOverviewInput,
  type WindowDragOutcome,
  type WorkspaceConfigureInput,
} from '@/bridge/generated';

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function formatBridgeError(err: unknown): string {
  if (typeof err === 'string') return err;
  if (err instanceof Error) return err.message;
  if (err && typeof err === 'object' && 'message' in err) {
    const msg = (err as { message?: unknown }).message;
    if (typeof msg === 'string' && msg.trim().length > 0) return msg;
  }
  return '操作失败';
}

let browserSettings: SettingsSnapshot = {
  ...DEFAULT_SETTINGS,
  preferences: { ...DEFAULT_SETTINGS.preferences },
};

let browserPanelOpen = false;
let browserPetOverlay: PetOverlayState = { ...DEFAULT_PET_OVERLAY };

export const homieBridge = {
  // Domain 1: machine
  async getMachineSnapshot(): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_SNAPSHOT);
  },

  async pairMachine(input: PairMachineInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以配对 O-Machine 主机');
    }
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_PAIR, { input });
  },

  async connectDirect(input: DirectConnectInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以连接 O-Machine 主机');
    }
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_CONNECT_DIRECT, { input });
  },

  async selectMachine(name: string): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_SELECT, { name });
  },

  async renameMachine(input: RenameMachineInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_RENAME, { input });
  },

  async removeMachine(name: string): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_REMOVE, { name });
  },

  async reconnectMachine(): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_RECONNECT);
  },

  async createPairingTicket(input: CreatePairingTicketInput): Promise<IssuedPairingTicket> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后生成配对码');
    }
    return invoke<IssuedPairingTicket>(HOMIE_COMMANDS.MACHINE_CREATE_PAIRING_TICKET, { input });
  },

  async listPairingTickets(): Promise<PendingPairingTicket[]> {
    if (!isTauriRuntime()) return [];
    return invoke<PendingPairingTicket[]>(HOMIE_COMMANDS.MACHINE_LIST_PAIRING_TICKETS);
  },

  async revokePairingTicket(ticketId: string): Promise<boolean> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后撤销配对码');
    }
    return invoke<boolean>(HOMIE_COMMANDS.MACHINE_REVOKE_PAIRING_TICKET, { ticketId });
  },

  // Domain 2: chat
  interactiveAnswer(session: string, request: AnswerRequest) {
    return invoke<AnswerView>(HOMIE_COMMANDS.INTERACTIVE_ANSWER, { session, request });
  },

  reviewTodo(session: string, target: TodoTarget) {
    return invoke<TodoReview>(HOMIE_COMMANDS.REVIEW_TODO, { session, target });
  },

  confirmTodo(session: string, review: TodoReview) {
    return invoke<void>(HOMIE_COMMANDS.CONFIRM_TODO, { session, review });
  },

  async getChatSnapshot(): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_CHAT;
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_SNAPSHOT);
  },

  async sendMessage(input: SendMessageInput): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 主机');
    }
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_SEND, { input });
  },

  async cancelTurn(turnId?: number | null): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.CHAT_CANCEL, { turnId: turnId ?? null });
  },

  async loadHistory(input: ChatHistoryInput): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_CHAT;
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_LOAD_HISTORY, { input });
  },

  async chatAttachments(input: AttachmentQuery): Promise<AttachmentPage> {
    if (!isTauriRuntime()) throw new Error('请先连接 O-Machine');
    return invoke<AttachmentPage>(HOMIE_COMMANDS.CHAT_ATTACHMENTS, { input });
  },

  async chatAttachmentSource(input: AttachmentReference): Promise<ChatMessage> {
    if (!isTauriRuntime()) throw new Error('请先连接 O-Machine');
    return invoke<ChatMessage>(HOMIE_COMMANDS.CHAT_ATTACHMENT_SOURCE, { input });
  },

  async searchHistory(input: ChatSearchInput): Promise<ChatSearchResult> {
    if (!isTauriRuntime()) {
      return { matches: [], hasMore: false, nextBeforeId: null };
    }
    return invoke<ChatSearchResult>(HOMIE_COMMANDS.CHAT_SEARCH, { input });
  },

  // Domain 3: bot
  async getBotsSnapshot(): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_SNAPSHOT);
  },

  async queryBots(input: BotQueryInput): Promise<BotQueryPage> {
    if (!isTauriRuntime()) return { items: [], hasMore: false };
    return invoke<BotQueryPage>(HOMIE_COMMANDS.BOT_QUERY, { input });
  },

  async openBot(botId: string | null): Promise<BotThreadSnapshot | null> {
    if (!isTauriRuntime()) return null;
    return invoke<BotThreadSnapshot | null>(HOMIE_COMMANDS.BOT_OPEN, { botId });
  },

  async loadBotHistory(input: BotHistoryInput): Promise<BotThreadSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 主机');
    }
    return invoke<BotThreadSnapshot>(HOMIE_COMMANDS.BOT_LOAD_HISTORY, { input });
  },

  async spawnBot(input: BotSpawnInput): Promise<BotThreadSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 主机');
    }
    return invoke<BotThreadSnapshot>(HOMIE_COMMANDS.BOT_SPAWN, { input });
  },

  async talkBot(input: BotTalkInput): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_TALK, { input });
  },

  async patchBot(input: BotPatchInput): Promise<BotThreadSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 主机');
    }
    return invoke<BotThreadSnapshot>(HOMIE_COMMANDS.BOT_PATCH, { input });
  },

  async summarizeBotProfile(botId: string): Promise<BotThreadSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 主机');
    }
    return invoke<BotThreadSnapshot>(HOMIE_COMMANDS.BOT_SUMMARIZE_PROFILE, { botId });
  },

  async stopBot(botId: string): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_STOP, { botId });
  },

  async closeBot(botId: string): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_CLOSE, { botId });
  },

  async listBotCapabilityGroups(): Promise<BotCapabilityGroupItem[]> {
    if (!isTauriRuntime()) return [];
    return invoke<BotCapabilityGroupItem[]>(HOMIE_COMMANDS.BOT_CAPABILITY_GROUPS);
  },

  // Domain 4: extension
  async getExtensionsSnapshot(): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSION_SNAPSHOT);
  },

  async refreshExtensions(): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSION_REFRESH);
  },

  async getExtensionDetail(id: string): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_GET, { id });
  },

  async toggleExtension(input: ExtensionToggleInput): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSION_TOGGLE, { input });
  },

  async reloadExtension(id: string): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSION_RELOAD, { id });
  },

  async removeExtension(id: string): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSION_REMOVE, { id });
  },

  async getExtensionConfig(id: string): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_CONFIG_GET, { id });
  },

  async patchExtensionConfig(input: ExtensionConfigPatchInput): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_CONFIG_PATCH, { input });
  },

  async testExtensionConfig(id: string): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_CONFIG_TEST, { id });
  },

  async callExtensionControl(
    input: ExtensionControlCallInput,
  ): Promise<ExtensionControlCallOutput> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以调用扩展接口');
    }
    return invoke<ExtensionControlCallOutput>(HOMIE_COMMANDS.EXTENSION_CONTROL_CALL, { input });
  },

  async startExtensionOAuthLoopback(): Promise<OAuthLoopbackStart> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以启用本地 OAuth 自动回调');
    }
    return invoke<OAuthLoopbackStart>(HOMIE_COMMANDS.EXTENSION_OAUTH_START_LOOPBACK);
  },

  async waitExtensionOAuthLoopback(flowId: string): Promise<OAuthLoopbackCallback> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以等待 OAuth 回调');
    }
    return invoke<OAuthLoopbackCallback>(HOMIE_COMMANDS.EXTENSION_OAUTH_WAIT_LOOPBACK, { flowId });
  },

  async cancelExtensionOAuthLoopback(flowId: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.EXTENSION_OAUTH_CANCEL_LOOPBACK, { flowId });
  },

  // Domain 5: workspace
  async getWorkspaceSnapshot(): Promise<LocalWorkspaceState> {
    if (!isTauriRuntime()) return DEFAULT_WORKSPACE;
    return invoke<LocalWorkspaceState>(HOMIE_COMMANDS.WORKSPACE_SNAPSHOT);
  },

  async configureWorkspace(input: WorkspaceConfigureInput): Promise<LocalWorkspaceState> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以启用本地工作区');
    }
    return invoke<LocalWorkspaceState>(HOMIE_COMMANDS.WORKSPACE_CONFIGURE, { input });
  },

  // Domain 6: avatar
  async getAvatarSnapshot(): Promise<AvatarIntent> {
    if (!isTauriRuntime()) {
      return {
        ...DEFAULT_AVATAR,
        dnd: browserSettings.preferences.dnd,
        phase: browserSettings.preferences.dnd ? 'sleepy' : 'idle',
      };
    }
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_SNAPSHOT);
  },

  async interactAvatar(input: AvatarInteraction): Promise<AvatarIntent> {
    if (!isTauriRuntime()) {
      return {
        ...DEFAULT_AVATAR,
        dnd: browserSettings.preferences.dnd,
        phase: browserSettings.preferences.dnd
          ? 'sleepy'
          : input.kind === 'typing' && input.active
            ? 'typing'
            : 'idle',
        mood: input.kind === 'poke' ? 'happy' : 'curious',
      };
    }
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_INTERACT, { input });
  },

  async dismissAvatarBubble(bubbleId?: string): Promise<AvatarIntent> {
    if (!isTauriRuntime()) return DEFAULT_AVATAR;
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_DISMISS_BUBBLE, {
      bubbleId: bubbleId ?? null,
    });
  },

  // Domain 7: settings
  async getSettingsSnapshot(): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) return browserSettings;
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_SNAPSHOT);
  },

  async patchSettings(input: SettingsPatchInput): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) {
      browserSettings = {
        ...browserSettings,
        preferences: {
          ...browserSettings.preferences,
          ...(input.theme !== null ? { theme: input.theme } : {}),
          ...(input.panelSkin !== null ? { panelSkin: input.panelSkin } : {}),
          ...(input.avatarSkin !== null ? { avatarSkin: input.avatarSkin } : {}),
          ...(input.avatarRoundness !== null ? { avatarRoundness: input.avatarRoundness } : {}),
          ...(input.avatarSize !== null ? { avatarSize: input.avatarSize } : {}),
          ...(input.wakeShortcut !== null ? { wakeShortcut: input.wakeShortcut } : {}),
          ...(input.petAlwaysOnTop !== null ? { petAlwaysOnTop: input.petAlwaysOnTop } : {}),
          ...(input.dnd !== null ? { dnd: input.dnd } : {}),
          ...(input.launchAtLogin !== null ? { launchAtLogin: input.launchAtLogin } : {}),
          ...(input.downloadDir !== null
            ? { downloadDir: input.downloadDir.trim() ? input.downloadDir.trim() : null }
            : {}),
        },
        ...(input.downloadDir !== null
          ? {
              resolvedDownloadDir: input.downloadDir.trim()
                ? input.downloadDir.trim()
                : DEFAULT_SETTINGS.resolvedDownloadDir,
            }
          : {}),
      };
      return browserSettings;
    }
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_PATCH, { input });
  },

  // Domain 8: window
  async getPanelWindowState(): Promise<PanelWindowState> {
    if (!isTauriRuntime()) return { open: browserPanelOpen };
    return invoke<PanelWindowState>(HOMIE_COMMANDS.WINDOW_PANEL_STATE);
  },

  async openPanel(): Promise<void> {
    if (!isTauriRuntime()) {
      browserPanelOpen = true;
      return;
    }
    await invoke<void>(HOMIE_COMMANDS.WINDOW_OPEN_PANEL);
  },

  async hidePanel(): Promise<void> {
    if (!isTauriRuntime()) {
      browserPanelOpen = false;
      return;
    }
    await invoke<void>(HOMIE_COMMANDS.WINDOW_HIDE_PANEL);
  },

  async togglePanel(): Promise<PanelWindowState> {
    if (!isTauriRuntime()) {
      browserPanelOpen = !browserPanelOpen;
      return { open: browserPanelOpen };
    }
    return invoke<PanelWindowState>(HOMIE_COMMANDS.WINDOW_TOGGLE_PANEL);
  },

  async setPanelChatActive(active: boolean): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_SET_PANEL_CHAT_ACTIVE, { active });
  },

  async togglePetDock(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_TOGGLE_PET_DOCK);
  },

  async getPetOverlayState(): Promise<PetOverlayState> {
    if (!isTauriRuntime()) return { ...browserPetOverlay };
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_PET_OVERLAY_STATE);
  },

  async setPetTray(tray: PetTrayMode): Promise<PetOverlayState> {
    if (!isTauriRuntime()) {
      browserPetOverlay = { ...browserPetOverlay, tray };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_SET_PET_TRAY, { tray });
  },

  async openPetComposer(attachments: string[] = []): Promise<PetOverlayState> {
    if (!isTauriRuntime()) {
      const merged = Array.from(
        new Set([
          ...browserPetOverlay.stagedUploadIds,
          ...attachments.map((p) => p.trim()).filter(Boolean),
        ]),
      );
      browserPetOverlay = {
        ...browserPetOverlay,
        tray: 'composer',
        stagedUploadIds: merged,
      };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_OPEN_PET_COMPOSER, { attachments });
  },

  async pickPetFiles(): Promise<PetOverlayState> {
    if (!isTauriRuntime()) return { ...browserPetOverlay };
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_PICK_PET_FILES);
  },

  async clearPetAttachments(uploadId?: string): Promise<PetOverlayState> {
    if (!isTauriRuntime()) {
      browserPetOverlay = {
        ...browserPetOverlay,
        stagedUploadIds: uploadId
          ? browserPetOverlay.stagedUploadIds.filter((item) => item !== uploadId)
          : [],
      };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_CLEAR_PET_ATTACHMENTS, {
      uploadId: uploadId ?? null,
    });
  },

  async setPetBubbleFolded(folded: boolean): Promise<PetOverlayState> {
    if (!isTauriRuntime()) {
      browserPetOverlay = { ...browserPetOverlay, bubbleFolded: folded };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_SET_PET_BUBBLE_FOLDED, { folded });
  },

  async hidePetSatellite(kind: PetSatelliteKind): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_HIDE_PET_SATELLITE, { kind });
  },

  async showPetContextMenu(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_SHOW_PET_MENU);
  },

  async trackWindowDrag(): Promise<WindowDragOutcome> {
    if (!isTauriRuntime()) {
      return { moved: false, movedDist: 0, holdMs: 0, shook: false };
    }
    return invoke<WindowDragOutcome>(HOMIE_COMMANDS.WINDOW_TRACK_DRAG);
  },

  async stopWindowDrag(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_STOP_DRAG);
  },

  async openExternalUrl(url: string): Promise<void> {
    if (!isTauriRuntime()) {
      if (typeof window !== 'undefined') {
        window.open(url, '_blank', 'noopener,noreferrer');
      }
      return;
    }
    await invoke<void>(HOMIE_COMMANDS.WINDOW_OPEN_EXTERNAL_URL, { url });
  },

  async revealPath(path: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_REVEAL_PATH, { path });
  },

  // Domain 9: telemetry
  async getTelemetryOverview(input: TelemetryOverviewInput): Promise<TelemetryOverview> {
    if (!isTauriRuntime()) {
      return { ...DEFAULT_TELEMETRY_OVERVIEW, window: input.window };
    }
    return invoke<TelemetryOverview>(HOMIE_COMMANDS.TELEMETRY_OVERVIEW, { input });
  },

  async reportClientError(input: ClientErrorReportInput): Promise<void> {
    if (!isTauriRuntime()) return;
    try {
      await invoke<void>(HOMIE_COMMANDS.TELEMETRY_REPORT_CLIENT_ERROR, { input });
    } catch {
      // Never cascade errors while logging a client error.
    }
  },

  // Domain 10: oracle
  async getOracleSnapshot(): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_ORACLE;
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_SNAPSHOT);
  },

  async patchOracleDefaults(input: OracleDefaultsPatchInput): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后修改默认模型');
    }
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_PATCH_DEFAULTS, { input });
  },

  async putOracleProvider(input: OracleProviderPutInput): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后保存模型供应商');
    }
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_PUT_PROVIDER, { input });
  },

  async deleteOracleProvider(id: string): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_ORACLE;
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_DELETE_PROVIDER, { id });
  },

  async resetOracleProvider(id: string): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_ORACLE;
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_RESET_PROVIDER, { id });
  },

  async putOracleRoute(input: OracleRoutePutInput): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后保存模型路由');
    }
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_PUT_ROUTE, { input });
  },

  async deleteOracleRoute(alias: string): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_ORACLE;
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_DELETE_ROUTE, { alias });
  },

  async resetOracleRoute(alias: string): Promise<OracleSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_ORACLE;
    return invoke<OracleSnapshot>(HOMIE_COMMANDS.ORACLE_RESET_ROUTE, { alias });
  },

  async queryOracleCatalog(input: OracleCatalogQueryInput): Promise<OracleCatalogSnapshot> {
    if (!isTauriRuntime()) return { providers: [], models: [] };
    return invoke<OracleCatalogSnapshot>(HOMIE_COMMANDS.ORACLE_CATALOG, { input });
  },

  async probeOracle(input: OracleProbeInput): Promise<OracleProbeReport> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后测试模型连通性');
    }
    return invoke<OracleProbeReport>(HOMIE_COMMANDS.ORACLE_PROBE, { input });
  },

  // Domain 11: blob
  async getBlobUploadSnapshot(): Promise<BlobUploadItem[]> {
    if (!isTauriRuntime()) return [];
    return invoke<BlobUploadItem[]>(HOMIE_COMMANDS.BLOB_UPLOAD_SNAPSHOT);
  },

  async stageBlobUploads(input: BlobStageUploadsInput): Promise<BlobUploadItem[]> {
    if (!isTauriRuntime()) return [];
    return invoke<BlobUploadItem[]>(HOMIE_COMMANDS.BLOB_STAGE_UPLOADS, { input });
  },

  async stageHistoryAttachment(input: AttachmentReference): Promise<BlobUploadItem> {
    if (!isTauriRuntime()) throw new Error('请先连接 O-Machine');
    return invoke<BlobUploadItem>(HOMIE_COMMANDS.BLOB_STAGE_HISTORY, { input });
  },

  async blobPreview(input: BlobPreviewInput): Promise<string> {
    if (!isTauriRuntime()) throw new Error('请先连接 O-Machine');
    return invoke<string>(HOMIE_COMMANDS.BLOB_PREVIEW, { input });
  },

  async cancelBlobUpload(uploadId: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.BLOB_CANCEL_UPLOAD, { uploadId });
  },

  async retryBlobUpload(uploadId: string): Promise<BlobUploadItem> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后重试附件上传');
    }
    return invoke<BlobUploadItem>(HOMIE_COMMANDS.BLOB_RETRY_UPLOAD, { uploadId });
  },

  async readBlobText(input: BlobReadTextInput): Promise<BlobReadTextOutput> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后预览附件内容');
    }
    return invoke<BlobReadTextOutput>(HOMIE_COMMANDS.BLOB_READ_TEXT, { input });
  },

  async downloadBlob(input: BlobDownloadInput): Promise<BlobDownloadOutput> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后下载附件');
    }
    return invoke<BlobDownloadOutput>(HOMIE_COMMANDS.BLOB_DOWNLOAD, { input });
  },

  async openBlobNative(input: BlobOpenNativeInput): Promise<BlobOpenNativeOutput> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端连接 O-Machine 后调用系统应用打开附件');
    }
    return invoke<BlobOpenNativeOutput>(HOMIE_COMMANDS.BLOB_OPEN_NATIVE, { input });
  },

  async presignBlob(input: BlobPresignInput): Promise<BlobPresignOutput> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以预览媒体文件');
    }
    return invoke<BlobPresignOutput>(HOMIE_COMMANDS.BLOB_PRESIGN, { input });
  },

  // Native OS plugins (strictly encapsulated in bridge/)
  async pickFiles(): Promise<string[]> {
    if (!isTauriRuntime()) return [];
    return invoke<string[]>(HOMIE_COMMANDS.WINDOW_PICK_FILES);
  },

  async pickDirectory(options?: { title?: string; defaultPath?: string }): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    return invoke<string | null>(HOMIE_COMMANDS.WINDOW_PICK_DIRECTORY, {
      input: {
        title: options?.title ?? null,
        defaultPath: options?.defaultPath ?? null,
      },
    });
  },

  async onFileDrop(
    onDrop: (paths: string[]) => void,
    onHoverChange?: (hovering: boolean) => void,
  ): Promise<UnlistenFn> {
    if (!isTauriRuntime()) return () => {};
    const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
    return getCurrentWebviewWindow().onDragDropEvent((event) => {
      if (event.payload.type === 'enter' || event.payload.type === 'over') {
        onHoverChange?.(true);
      } else if (event.payload.type === 'leave') {
        onHoverChange?.(false);
      } else if (event.payload.type === 'drop') {
        onHoverChange?.(false);
        if (event.payload.paths.length > 0) {
          onDrop(event.payload.paths);
        }
      }
    });
  },

  async notifyIfHidden(title: string, body: string): Promise<void> {
    if (!isTauriRuntime()) return;
    try {
      const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
      const win = getCurrentWebviewWindow();
      const [visible, focused] = await Promise.all([win.isVisible(), win.isFocused()]);
      if (visible && focused) return;

      const { isPermissionGranted, requestPermission, sendNotification } = await import(
        '@tauri-apps/plugin-notification'
      );
      let granted = await isPermissionGranted();
      if (!granted) {
        const perm = await requestPermission();
        granted = perm === 'granted';
      }
      if (granted) {
        sendNotification({ title, body });
      }
    } catch {
      // Non-fatal: desktop notifications are advisory only.
    }
  },

  async onEvent<T>(event: HomieEventName, handler: (payload: T) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<T>(event, (ev) => handler(ev.payload));
  },
};

export { HOMIE_EVENTS };
