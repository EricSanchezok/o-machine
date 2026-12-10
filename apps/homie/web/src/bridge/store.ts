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
  LocalWorkspaceState,
  MachineSnapshot,
  PairMachineInput,
  SendMessageInput,
  SettingsPatchInput,
  SettingsSnapshot,
  StagedAttachmentsEvent,
  ThemeMode,
  WorkspaceConfigureInput,
} from '@/bridge/generated';
import { DEFAULT_SKIN_ID, resolveSkinId } from '@/design/skins';

export type PanelTabId = 'chat' | 'bots' | 'extensions' | 'settings';

interface HomieStoreState {
  hydrated: boolean;
  activeTab: PanelTabId;
  commandOpen: boolean;
  hasUnreadSignal: boolean;
  stagedAttachments: string[];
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
  subscribe: () => Promise<() => void>;

  pairMachine: (input: PairMachineInput) => Promise<MachineSnapshot>;
  connectDirect: (input: DirectConnectInput) => Promise<MachineSnapshot>;
  selectMachine: (name: string) => Promise<MachineSnapshot>;
  removeMachine: (name: string) => Promise<MachineSnapshot>;
  reconnectMachine: () => Promise<MachineSnapshot>;

  sendMessage: (input: SendMessageInput) => Promise<ChatSnapshot>;
  cancelTurn: () => Promise<void>;
  loadHistory: (input: ChatHistoryInput) => Promise<ChatSnapshot>;

  talkBot: (input: BotTalkInput) => Promise<BotsSnapshot>;
  stopBot: (botId: string) => Promise<boolean>;
  closeBot: (botId: string) => Promise<BotsSnapshot>;

  refreshExtensions: () => Promise<ExtensionsSnapshot>;
  configureWorkspace: (input: WorkspaceConfigureInput) => Promise<LocalWorkspaceState>;

  updateSettings: (patch: Partial<SettingsPatchInput>) => Promise<void>;
  interactAvatar: (interaction: AvatarInteraction) => Promise<void>;
  dismissBubble: () => Promise<void>;
  syncPetDock: () => Promise<void>;
  appendStagedAttachments: (paths: string[]) => void;
  consumeStagedAttachments: () => string[];
}

function applyAppearanceToDocument(theme: ThemeMode, skin: string): void {
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', theme);
    document.documentElement.setAttribute('data-skin', resolveSkinId(skin));
  }
}

export const useHomieStore = create<HomieStoreState>((set, get) => ({
  hydrated: false,
  activeTab: 'chat',
  commandOpen: false,
  hasUnreadSignal: false,
  stagedAttachments: [],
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
    bubble: null,
  },
  chat: {
    messages: [],
    stream: {
      active: false,
      turnId: null,
      reasoningText: '',
      textPreview: '',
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
      skin: DEFAULT_SKIN_ID,
      avatarSkin: 'auto',
      avatarRoundness: 50,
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
      hasUnreadSignal: activeTab === 'extensions' ? false : prev.hasUnreadSignal,
    })),

  setCommandOpen: (commandOpen) => set({ commandOpen }),

  hydrate: async () => {
    const [machine, avatar, chat, bots, extensions, workspace, settings] = await Promise.all([
      homieBridge.getMachineSnapshot(),
      homieBridge.getAvatarIntent(),
      homieBridge.getChatSnapshot(),
      homieBridge.getBotsSnapshot(),
      homieBridge.getExtensionsSnapshot(),
      homieBridge.getWorkspaceSnapshot(),
      homieBridge.getSettingsSnapshot(),
    ]);
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.skin);
    set({ hydrated: true, machine, avatar, chat, bots, extensions, workspace, settings });
  },

  subscribe: async () => {
    const unlisteners = await Promise.all([
      homieBridge.onEvent<MachineSnapshot>(HOMIE_EVENTS.MACHINE_CHANGED, (machine) => {
        set({ machine });
      }),
      homieBridge.onEvent<AvatarIntent>(HOMIE_EVENTS.AVATAR_CHANGED, (avatar) => {
        const prevBubbleId = get().avatar.bubble?.id;
        const nextBubble = avatar.bubble;
        if (nextBubble && nextBubble.id !== prevBubbleId && !avatar.dnd) {
          void homieBridge.notifyIfHidden('Homie', nextBubble.text);
        }
        set({ avatar });
      }),
      homieBridge.onEvent<ChatSnapshot>(HOMIE_EVENTS.CHAT_CHANGED, (chat) => {
        set({ chat });
      }),
      homieBridge.onEvent<StagedAttachmentsEvent>(
        HOMIE_EVENTS.CHAT_ATTACHMENTS_STAGED,
        (payload) => {
          if (payload.paths.length === 0) return;
          set((prev) => ({
            activeTab: 'chat',
            stagedAttachments: Array.from(new Set([...prev.stagedAttachments, ...payload.paths])),
          }));
        },
      ),
      homieBridge.onEvent<BotsSnapshot>(HOMIE_EVENTS.BOT_CHANGED, (bots) => {
        const prevFailedIds = new Set(
          get()
            .bots.bots.filter((b) => b.status === 'failed')
            .map((b) => b.id),
        );
        const newlyFailed = bots.bots.find(
          (b) => b.status === 'failed' && !prevFailedIds.has(b.id),
        );
        if (newlyFailed && !get().settings.preferences.dnd) {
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
        if (get().activeTab !== 'extensions') {
          set({ hasUnreadSignal: true });
        }
      }),
      homieBridge.onEvent<LocalWorkspaceState>(HOMIE_EVENTS.WORKSPACE_CHANGED, (workspace) => {
        set({ workspace });
      }),
      homieBridge.onEvent<SettingsSnapshot>(HOMIE_EVENTS.SETTINGS_CHANGED, (settings) => {
        applyAppearanceToDocument(settings.preferences.theme, settings.preferences.skin);
        set({ settings });
      }),
    ]);
    return () => {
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
    set({ chat });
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

  configureWorkspace: async (input) => {
    const workspace = await homieBridge.configureWorkspace(input);
    set({ workspace });
    return workspace;
  },

  updateSettings: async (partial) => {
    const patch: SettingsPatchInput = {
      theme: partial.theme ?? null,
      skin: partial.skin ?? null,
      avatarSkin: partial.avatarSkin ?? null,
      avatarRoundness: partial.avatarRoundness ?? null,
      wakeShortcut: partial.wakeShortcut ?? null,
      petAlwaysOnTop: partial.petAlwaysOnTop ?? null,
      dnd: partial.dnd ?? null,
      launchAtLogin: partial.launchAtLogin ?? null,
    };
    const settings = await homieBridge.updateSettings(patch);
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.skin);
    const avatar = await homieBridge.getAvatarIntent();
    set({ settings, avatar });
  },

  interactAvatar: async (interaction) => {
    const avatar = await homieBridge.interactAvatar(interaction);
    set({ avatar });
  },

  dismissBubble: async () => {
    const avatar = await homieBridge.dismissAvatarBubble();
    set({ avatar });
  },

  syncPetDock: async () => {
    const avatar = await homieBridge.syncPetDock();
    set({ avatar });
  },

  appendStagedAttachments: (paths) => {
    if (paths.length === 0) return;
    set((prev) => ({
      activeTab: 'chat',
      stagedAttachments: Array.from(new Set([...prev.stagedAttachments, ...paths])),
    }));
  },

  consumeStagedAttachments: () => {
    const current = get().stagedAttachments;
    if (current.length > 0) {
      set({ stagedAttachments: [] });
    }
    return current;
  },
}));
