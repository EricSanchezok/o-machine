import { create } from 'zustand';
import { HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import type {
  AvatarIntent,
  AvatarInteraction,
  BotsSnapshot,
  BotTalkInput,
  ChatHistoryInput,
  ChatSnapshot,
  DirectConnectInput,
  ExtensionSignalEvent,
  ExtensionsSnapshot,
  ExtensionToggleInput,
  LocalWorkspaceState,
  MachineSnapshot,
  PairMachineInput,
  PanelWindowState,
  PetOverlayState,
  PetTrayMode,
  RenameMachineInput,
  SendMessageInput,
  SettingsPatchInput,
  SettingsSnapshot,
  ThemeMode,
  WorkspaceConfigureInput,
} from '@/bridge/generated';
import { DEFAULT_SKIN_ID, resolveSkinId } from '@/design/skins';

export type PanelTabId =
  | 'chat'
  | 'bots'
  | 'overview'
  | 'extensions'
  | 'machines'
  | 'models'
  | 'settings'
  | `ext:${string}`;

interface HomieStoreState {
  hydrated: boolean;
  panelOpen: boolean;
  petOverlay: PetOverlayState;
  activeTab: PanelTabId;
  commandOpen: boolean;
  hasUnreadSignal: boolean;
  machine: MachineSnapshot;
  avatar: AvatarIntent;
  chat: ChatSnapshot;
  bots: BotsSnapshot;
  extensions: ExtensionsSnapshot;
  workspace: LocalWorkspaceState;
  settings: SettingsSnapshot;

  setActiveTab: (tab: PanelTabId) => void;
  setCommandOpen: (open: boolean) => void;
  hydrate: () => Promise<void>;
  subscribe: (options?: { notifications?: boolean }) => Promise<() => void>;

  pairMachine: (input: PairMachineInput) => Promise<MachineSnapshot>;
  connectDirect: (input: DirectConnectInput) => Promise<MachineSnapshot>;
  selectMachine: (name: string) => Promise<MachineSnapshot>;
  renameMachine: (input: RenameMachineInput) => Promise<MachineSnapshot>;
  removeMachine: (name: string) => Promise<MachineSnapshot>;
  reconnectMachine: () => Promise<MachineSnapshot>;

  sendMessage: (input: SendMessageInput) => Promise<ChatSnapshot>;
  cancelTurn: () => Promise<void>;
  loadHistory: (input: ChatHistoryInput) => Promise<ChatSnapshot>;

  talkBot: (input: BotTalkInput) => Promise<BotsSnapshot>;
  stopBot: (botId: string) => Promise<boolean>;
  closeBot: (botId: string) => Promise<BotsSnapshot>;

  refreshExtensions: () => Promise<ExtensionsSnapshot>;
  toggleExtension: (input: ExtensionToggleInput) => Promise<ExtensionsSnapshot>;
  reloadExtension: (id: string) => Promise<ExtensionsSnapshot>;
  removeExtension: (id: string) => Promise<ExtensionsSnapshot>;
  configureWorkspace: (input: WorkspaceConfigureInput) => Promise<LocalWorkspaceState>;

  patchSettings: (patch: Partial<SettingsPatchInput>) => Promise<void>;
  interactAvatar: (interaction: AvatarInteraction) => Promise<void>;
  dismissAvatarBubble: (bubbleId?: string) => Promise<void>;
  togglePanel: () => Promise<boolean>;
  setPetTray: (tray: PetTrayMode) => Promise<PetOverlayState>;
  openPetComposer: (attachments?: string[]) => Promise<PetOverlayState>;
  clearPetAttachments: (path?: string) => Promise<PetOverlayState>;
  setPetBubbleFolded: (folded: boolean) => Promise<PetOverlayState>;
}

function applyAppearanceToDocument(theme: ThemeMode, panelSkin: string): void {
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', theme);
    document.documentElement.setAttribute('data-skin', resolveSkinId(panelSkin));
  }
}

/**
 * Reuses unchanged nested object references across 20Hz `homie://avatar/changed` payloads so
 * `useShallow` selectors on `PetSurface` / `PetBubble` experience 0 React re-renders during gaze.
 */
function stabilizeAvatarIntent(prev: AvatarIntent, next: AvatarIntent): AvatarIntent {
  const gaze =
    prev.gaze.dx === next.gaze.dx &&
    prev.gaze.dy === next.gaze.dy &&
    prev.gaze.isNear === next.gaze.isNear
      ? prev.gaze
      : next.gaze;

  const dock =
    prev.dock.side === next.dock.side && prev.dock.peeking === next.dock.peeking
      ? prev.dock
      : next.dock;

  const cue =
    prev.cue === next.cue ||
    (prev.cue !== null &&
      next.cue !== null &&
      prev.cue.id === next.cue.id &&
      prev.cue.kind === next.cue.kind)
      ? prev.cue
      : next.cue;

  const bubblesSame =
    prev.bubbles.length === next.bubbles.length &&
    prev.bubbles.every((item, idx) => {
      const other = next.bubbles[idx];
      return (
        other !== undefined &&
        item.id === other.id &&
        item.text === other.text &&
        item.truncated === other.truncated
      );
    });
  const bubbles = bubblesSame ? prev.bubbles : next.bubbles;

  const activeBotsSame =
    prev.activeBots.length === next.activeBots.length &&
    prev.activeBots.every((bot, idx) => {
      const other = next.activeBots[idx];
      return (
        other !== undefined &&
        bot.id === other.id &&
        bot.name === other.name &&
        bot.status === other.status
      );
    });
  const activeBots = activeBotsSame ? prev.activeBots : next.activeBots;

  if (
    prev.connection === next.connection &&
    prev.phase === next.phase &&
    prev.mood === next.mood &&
    prev.activeCapability === next.activeCapability &&
    prev.audioLevel === next.audioLevel &&
    prev.unreadCount === next.unreadCount &&
    prev.dnd === next.dnd &&
    gaze === prev.gaze &&
    dock === prev.dock &&
    cue === prev.cue &&
    bubbles === prev.bubbles &&
    activeBots === prev.activeBots
  ) {
    return prev;
  }

  return {
    ...next,
    gaze,
    dock,
    cue,
    bubbles,
    activeBots,
  };
}

export const useHomieStore = create<HomieStoreState>((set, get) => ({
  hydrated: false,
  panelOpen: false,
  petOverlay: {
    tray: 'closed',
    trayPlacement: 'below',
    bubbleFolded: false,
    stagedAttachments: [],
    trayAnchorXPt: 156,
    bubbleAnchorXPt: 174,
    trayAlign: 'center',
    bubbleAlign: 'center',
  },
  activeTab: 'chat',
  commandOpen: false,
  hasUnreadSignal: false,
  machine: {
    connection: 'unpaired',
    activeMachine: null,
    machines: [],
    lastError: null,
  },
  avatar: {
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
  },
  chat: {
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
  },
  bots: { bots: [], runningCount: 0 },
  extensions: {
    extensions: [],
    controlServices: [],
    declaredSignals: [],
    recentSignals: [],
  },
  workspace: {
    enabled: false,
    status: 'disabled',
    extensionId: null,
    rootDir: null,
    lastError: null,
  },
  settings: {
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
  },

  setActiveTab: (activeTab) =>
    set((prev) => ({
      activeTab,
      hasUnreadSignal:
        activeTab === 'extensions' || activeTab.startsWith('ext:') ? false : prev.hasUnreadSignal,
    })),

  setCommandOpen: (commandOpen) => set({ commandOpen }),

  hydrate: async () => {
    const [machine, avatar, chat, bots, extensions, workspace, settings, panelState, petOverlay] =
      await Promise.all([
        homieBridge.getMachineSnapshot(),
        homieBridge.getAvatarSnapshot(),
        homieBridge.getChatSnapshot(),
        homieBridge.getBotsSnapshot(),
        homieBridge.getExtensionsSnapshot(),
        homieBridge.getWorkspaceSnapshot(),
        homieBridge.getSettingsSnapshot(),
        homieBridge.getPanelWindowState(),
        homieBridge.getPetOverlayState(),
      ]);
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
    set({
      hydrated: true,
      panelOpen: panelState.open,
      petOverlay,
      machine,
      avatar,
      chat,
      bots,
      extensions,
      workspace,
      settings,
    });
  },

  subscribe: async (options) => {
    const allowNotifications = options?.notifications ?? true;
    let pendingStreamChat: ChatSnapshot | null = null;
    let streamChatRaf: number | null = null;

    const cancelPendingStreamChat = () => {
      if (streamChatRaf !== null) {
        cancelAnimationFrame(streamChatRaf);
        streamChatRaf = null;
      }
      pendingStreamChat = null;
    };

    const unlisteners = await Promise.all([
      homieBridge.onEvent<MachineSnapshot>(HOMIE_EVENTS.MACHINE_CHANGED, (machine) => {
        set({ machine });
      }),
      homieBridge.onEvent<AvatarIntent>(HOMIE_EVENTS.AVATAR_CHANGED, (avatar) => {
        const prevTopId = get().avatar.bubbles[0]?.id;
        const nextTop = avatar.bubbles[0];
        if (allowNotifications && nextTop && nextTop.id !== prevTopId && !avatar.dnd) {
          void homieBridge.notifyIfHidden('Homie', nextTop.text);
        }
        set((prev) => ({ avatar: stabilizeAvatarIntent(prev.avatar, avatar) }));
      }),
      homieBridge.onEvent<ChatSnapshot>(HOMIE_EVENTS.CHAT_CHANGED, (chat) => {
        const prev = get().chat;
        const isPureStreamDelta =
          chat.stream.active &&
          prev.stream.active &&
          chat.stream.silent === prev.stream.silent &&
          chat.stream.turnId === prev.stream.turnId &&
          chat.stream.steps.length === prev.stream.steps.length &&
          chat.messages.length === prev.messages.length;

        if (isPureStreamDelta) {
          pendingStreamChat = chat;
          if (streamChatRaf === null) {
            streamChatRaf = requestAnimationFrame(() => {
              streamChatRaf = null;
              const next = pendingStreamChat;
              pendingStreamChat = null;
              if (next) set({ chat: next });
            });
          }
          return;
        }

        cancelPendingStreamChat();
        set({ chat });
      }),
      homieBridge.onEvent<BotsSnapshot>(HOMIE_EVENTS.BOT_CHANGED, (bots) => {
        const prevFailedIds = new Set(
          get()
            .bots.bots.filter((b) => b.status === 'failed')
            .map((b) => b.id),
        );
        const newlyFailed = bots.bots.find(
          (b) => b.status === 'failed' && !prevFailedIds.has(b.id),
        );
        if (allowNotifications && newlyFailed && !get().settings.preferences.dnd) {
          void homieBridge.notifyIfHidden(
            newlyFailed.name,
            newlyFailed.statusNote ?? '任务执行异常',
          );
        }
        set({ bots });
      }),
      homieBridge.onEvent<ExtensionsSnapshot>(HOMIE_EVENTS.EXTENSION_CHANGED, (extensions) => {
        set({ extensions });
      }),
      homieBridge.onEvent<ExtensionSignalEvent>(HOMIE_EVENTS.EXTENSION_SIGNAL, () => {
        const cur = get().activeTab;
        if (cur !== 'extensions' && !cur.startsWith('ext:')) {
          set({ hasUnreadSignal: true });
        }
      }),
      homieBridge.onEvent<LocalWorkspaceState>(HOMIE_EVENTS.WORKSPACE_CHANGED, (workspace) => {
        set({ workspace });
      }),
      homieBridge.onEvent<SettingsSnapshot>(HOMIE_EVENTS.SETTINGS_CHANGED, (settings) => {
        applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
        set({ settings });
      }),
      homieBridge.onEvent<PanelWindowState>(HOMIE_EVENTS.WINDOW_PANEL_STATE, (state) => {
        set({ panelOpen: state.open });
      }),
      homieBridge.onEvent<PetOverlayState>(HOMIE_EVENTS.WINDOW_PET_OVERLAY, (petOverlay) => {
        set({ petOverlay });
      }),
    ]);
    return () => {
      cancelPendingStreamChat();
      for (const unlisten of unlisteners) unlisten();
    };
  },

  pairMachine: async (input) => {
    const machine = await homieBridge.pairMachine(input);
    set({ machine });
    return machine;
  },

  connectDirect: async (input) => {
    const machine = await homieBridge.connectDirect(input);
    set({ machine });
    return machine;
  },

  selectMachine: async (name) => {
    const machine = await homieBridge.selectMachine(name);
    set({ machine });
    return machine;
  },

  renameMachine: async (input) => {
    const machine = await homieBridge.renameMachine(input);
    set({ machine });
    return machine;
  },

  removeMachine: async (name) => {
    const machine = await homieBridge.removeMachine(name);
    set({ machine });
    return machine;
  },

  reconnectMachine: async () => {
    const machine = await homieBridge.reconnectMachine();
    set({ machine });
    return machine;
  },

  sendMessage: async (input) => {
    const chat = await homieBridge.sendMessage(input);
    set((prev) => {
      if (
        prev.chat.stream.active &&
        prev.chat.stream.turnId !== null &&
        chat.stream.turnId === null
      ) {
        return prev;
      }
      if (prev.chat.stream.active && !chat.stream.active) {
        return prev;
      }
      return { chat };
    });
    return chat;
  },

  cancelTurn: async () => {
    await homieBridge.cancelTurn();
  },

  loadHistory: async (input) => {
    const chat = await homieBridge.loadHistory(input);
    set({ chat });
    return chat;
  },

  talkBot: async (input) => {
    const bots = await homieBridge.talkBot(input);
    set({ bots });
    return bots;
  },

  stopBot: async (botId) => homieBridge.stopBot(botId),

  closeBot: async (botId) => {
    const bots = await homieBridge.closeBot(botId);
    set({ bots });
    return bots;
  },

  refreshExtensions: async () => {
    const extensions = await homieBridge.refreshExtensions();
    set({ extensions });
    return extensions;
  },

  toggleExtension: async (input) => {
    const extensions = await homieBridge.toggleExtension(input);
    set({ extensions });
    return extensions;
  },

  reloadExtension: async (id) => {
    const extensions = await homieBridge.reloadExtension(id);
    set({ extensions });
    return extensions;
  },

  removeExtension: async (id) => {
    const extensions = await homieBridge.removeExtension(id);
    set({ extensions });
    return extensions;
  },

  configureWorkspace: async (input) => {
    const workspace = await homieBridge.configureWorkspace(input);
    set({ workspace });
    return workspace;
  },

  patchSettings: async (partial) => {
    const patch: SettingsPatchInput = {
      theme: partial.theme ?? null,
      panelSkin: partial.panelSkin ?? null,
      avatarSkin: partial.avatarSkin ?? null,
      avatarRoundness: partial.avatarRoundness ?? null,
      avatarSize: partial.avatarSize ?? null,
      wakeShortcut: partial.wakeShortcut ?? null,
      petAlwaysOnTop: partial.petAlwaysOnTop ?? null,
      dnd: partial.dnd ?? null,
      launchAtLogin: partial.launchAtLogin ?? null,
    };
    const settings = await homieBridge.patchSettings(patch);
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
    const avatar = await homieBridge.getAvatarSnapshot();
    set((prev) => ({ settings, avatar: stabilizeAvatarIntent(prev.avatar, avatar) }));
  },

  interactAvatar: async (interaction) => {
    const avatar = await homieBridge.interactAvatar(interaction);
    set((prev) => ({ avatar: stabilizeAvatarIntent(prev.avatar, avatar) }));
  },

  dismissAvatarBubble: async (bubbleId) => {
    const avatar = await homieBridge.dismissAvatarBubble(bubbleId);
    set((prev) => ({ avatar: stabilizeAvatarIntent(prev.avatar, avatar) }));
  },

  togglePanel: async () => {
    const next = await homieBridge.togglePanel();
    set({ panelOpen: next.open });
    return next.open;
  },

  setPetTray: async (tray) => {
    const petOverlay = await homieBridge.setPetTray(tray);
    set({ petOverlay });
    return petOverlay;
  },

  openPetComposer: async (attachments = []) => {
    const petOverlay = await homieBridge.openPetComposer(attachments);
    set({ petOverlay });
    return petOverlay;
  },

  clearPetAttachments: async (path) => {
    const petOverlay = await homieBridge.clearPetAttachments(path);
    set({ petOverlay });
    return petOverlay;
  },

  setPetBubbleFolded: async (folded) => {
    const petOverlay = await homieBridge.setPetBubbleFolded(folded);
    set({ petOverlay });
    return petOverlay;
  },
}));
