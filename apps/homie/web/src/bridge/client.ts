import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  type AvatarIntent,
  type AvatarInteraction,
  type BotsSnapshot,
  type BotTalkInput,
  type ChatHistoryInput,
  type ChatSearchInput,
  type ChatSearchResult,
  type ChatSnapshot,
  type DirectConnectInput,
  type ExtensionConfigPatchInput,
  type ExtensionControlCallInput,
  type ExtensionControlCallOutput,
  type ExtensionSignalEmitInput,
  type ExtensionsSnapshot,
  type ExtensionToggleInput,
  HOMIE_COMMANDS,
  HOMIE_EVENTS,
  type HomieEventName,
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
import { DEFAULT_SKIN_ID } from '@/design/skins';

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

const DEFAULT_MACHINE: MachineSnapshot = {
  connection: 'unpaired',
  activeMachine: null,
  machines: [],
  lastError: null,
};

const DEFAULT_AVATAR: AvatarIntent = {
  connection: 'unpaired',
  phase: 'idle',
  mood: 'neutral',
  activeBots: [],
  activeCapability: null,
  cue: null,
  gaze: { dx: 0, dy: 0, isNear: false },
  dock: { side: 'none', peeking: false },
  audioLevel: 0,
  unreadCount: 0,
  dnd: false,
  bubbles: [],
};

const DEFAULT_CHAT: ChatSnapshot = {
  messages: [],
  stream: {
    active: false,
    silent: false,
    turnId: null,
    thinkingText: '',
    steps: [],
    activeCapability: null,
    lastError: null,
  },
  hasMoreHistory: false,
  oldestEventId: null,
};

const DEFAULT_BOTS: BotsSnapshot = {
  bots: [],
  runningCount: 0,
};

const DEFAULT_EXTENSIONS: ExtensionsSnapshot = {
  extensions: [],
  controlServices: [],
  declaredSignals: [],
  recentSignals: [],
};

const DEFAULT_WORKSPACE: LocalWorkspaceState = {
  enabled: false,
  status: 'disabled',
  extensionId: null,
  rootDir: null,
  lastError: null,
};

const DEFAULT_TELEMETRY_OVERVIEW: TelemetryOverview = {
  window: 'day',
  status: {
    foregroundContextTokens: 0,
    foregroundContextLimit: 0,
    foregroundBusy: false,
    activeBots: 0,
    activeExtensionSessions: 0,
    inferCallsTotal: 0,
    inferErrorsTotal: 0,
    capabilityCallsTotal: 0,
    platform: null,
  },
  summary: {
    calls: 0,
    inputTokens: 0,
    cachedReadTokens: 0,
    cachedWriteTokens: 0,
    outputTokens: 0,
    reasoningTokens: 0,
    costUsd: 0,
  },
  recentUsage: [],
  series: [],
};

const DEFAULT_ORACLE: OracleSnapshot = {
  defaults: {
    defaultModel: '',
    defaultReasoningEffort: null,
    botModel: null,
    botReasoningEffort: null,
    utilityModel: null,
  },
  providers: [],
  routes: [],
  models: [],
};

let browserSettings: SettingsSnapshot = {
  preferences: {
    theme: 'system',
    panelSkin: DEFAULT_SKIN_ID,
    avatarSkin: 'auto',
    avatarRoundness: 50,
    avatarSize: 108,
    wakeShortcut: 'Alt+Space',
    petAlwaysOnTop: true,
    dnd: false,
    launchAtLogin: false,
  },
  dataDir: '~/.o-machine-homie',
};

let browserPanelOpen = false;
let browserPetOverlay: PetOverlayState = {
  tray: 'closed',
  trayPlacement: 'below',
  bubbleFolded: false,
  stagedAttachments: [],
  trayAnchorXPt: 156,
  bubbleAnchorXPt: 174,
  trayAlign: 'center',
  bubbleAlign: 'center',
};

export const homieBridge = {
  // Domain 1: machine
  async getMachineSnapshot(): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_SNAPSHOT);
  },

  async pairMachine(input: PairMachineInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以配对 O-Machine 服务器');
    }
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_PAIR, { input });
  },

  async connectDirect(input: DirectConnectInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请在桌面端运行以连接 O-Machine 服务器');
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

  // Domain 2: chat
  async getChatSnapshot(): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_CHAT;
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_SNAPSHOT);
  },

  async sendMessage(input: SendMessageInput): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('请先在桌面端配对 O-Machine 服务器');
    }
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_SEND, { input });
  },

  async cancelTurn(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.CHAT_CANCEL);
  },

  async loadHistory(input: ChatHistoryInput): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_CHAT;
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_LOAD_HISTORY, { input });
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

  async talkBot(input: BotTalkInput): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_TALK, { input });
  },

  async stopBot(botId: string): Promise<boolean> {
    if (!isTauriRuntime()) return false;
    return invoke<boolean>(HOMIE_COMMANDS.BOT_STOP, { botId });
  },

  async closeBot(botId: string): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOT_CLOSE, { botId });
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

  async emitExtensionSignal(input: ExtensionSignalEmitInput): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_SIGNAL_EMIT, { input });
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

  async interactAvatar(interaction: AvatarInteraction): Promise<AvatarIntent> {
    if (!isTauriRuntime()) {
      return {
        ...DEFAULT_AVATAR,
        dnd: browserSettings.preferences.dnd,
        phase: browserSettings.preferences.dnd
          ? 'sleepy'
          : interaction.kind === 'typing' && interaction.active
            ? 'typing'
            : 'idle',
        mood: interaction.kind === 'poke' ? 'happy' : 'curious',
      };
    }
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_INTERACT, { interaction });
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

  async patchSettings(patch: SettingsPatchInput): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) {
      browserSettings = {
        ...browserSettings,
        preferences: {
          ...browserSettings.preferences,
          ...(patch.theme !== null ? { theme: patch.theme } : {}),
          ...(patch.panelSkin !== null ? { panelSkin: patch.panelSkin } : {}),
          ...(patch.avatarSkin !== null ? { avatarSkin: patch.avatarSkin } : {}),
          ...(patch.avatarRoundness !== null ? { avatarRoundness: patch.avatarRoundness } : {}),
          ...(patch.avatarSize !== null ? { avatarSize: patch.avatarSize } : {}),
          ...(patch.wakeShortcut !== null ? { wakeShortcut: patch.wakeShortcut } : {}),
          ...(patch.petAlwaysOnTop !== null ? { petAlwaysOnTop: patch.petAlwaysOnTop } : {}),
          ...(patch.dnd !== null ? { dnd: patch.dnd } : {}),
          ...(patch.launchAtLogin !== null ? { launchAtLogin: patch.launchAtLogin } : {}),
        },
      };
      return browserSettings;
    }
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_PATCH, { patch });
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

  async togglePet(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_TOGGLE_PET);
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
          ...browserPetOverlay.stagedAttachments,
          ...attachments.map((p) => p.trim()).filter(Boolean),
        ]),
      );
      browserPetOverlay = {
        ...browserPetOverlay,
        tray: 'composer',
        stagedAttachments: merged,
      };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_OPEN_PET_COMPOSER, { attachments });
  },

  async clearPetAttachments(path?: string): Promise<PetOverlayState> {
    if (!isTauriRuntime()) {
      browserPetOverlay = {
        ...browserPetOverlay,
        stagedAttachments: path
          ? browserPetOverlay.stagedAttachments.filter((item) => item !== path)
          : [],
      };
      return { ...browserPetOverlay };
    }
    return invoke<PetOverlayState>(HOMIE_COMMANDS.WINDOW_CLEAR_PET_ATTACHMENTS, {
      path: path ?? null,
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

  // Domain 9: telemetry
  async getTelemetryOverview(input: TelemetryOverviewInput): Promise<TelemetryOverview> {
    if (!isTauriRuntime()) {
      return { ...DEFAULT_TELEMETRY_OVERVIEW, window: input.window };
    }
    return invoke<TelemetryOverview>(HOMIE_COMMANDS.TELEMETRY_OVERVIEW, { input });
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

  // Native OS plugins (strictly encapsulated in bridge/)
  async pickFiles(): Promise<string[]> {
    if (!isTauriRuntime()) return [];
    const { open } = await import('@tauri-apps/plugin-dialog');
    const selected = await open({ multiple: true, directory: false });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  },

  async pickDirectory(): Promise<string | null> {
    if (!isTauriRuntime()) return null;
    const { open } = await import('@tauri-apps/plugin-dialog');
    const selected = await open({ multiple: false, directory: true });
    if (!selected || Array.isArray(selected)) return null;
    return selected;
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
