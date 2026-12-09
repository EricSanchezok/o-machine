import { create } from 'zustand';
import { HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import type {
  AvatarIntent,
  AvatarInteraction,
  BotsSnapshot,
  ChatSnapshot,
  ExtensionsSnapshot,
  LocalWorkspaceState,
  MachineSnapshot,
  SettingsPatchInput,
  SettingsSnapshot,
  ThemeMode,
} from '@/bridge/generated';

export type PanelTabId = 'chat' | 'bots' | 'extensions' | 'pairing' | 'settings';

interface HomieStoreState {
  hydrated: boolean;
  activeTab: PanelTabId;
  commandOpen: boolean;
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
  updateSettings: (patch: Partial<SettingsPatchInput>) => Promise<void>;
  interactAvatar: (interaction: AvatarInteraction) => Promise<void>;
}

function applyThemeToDocument(theme: ThemeMode): void {
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', theme);
  }
}

export const useHomieStore = create<HomieStoreState>((set) => ({
  hydrated: false,
  activeTab: 'chat',
  commandOpen: false,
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
    gaze: { dx: 0, dy: 0, isNear: false },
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
      wakeShortcut: 'Alt+Space',
      petAlwaysOnTop: true,
      dnd: false,
      launchAtLogin: false,
    },
    dataDir: '~/.o-machine-homie',
  },

  setActiveTab: (activeTab) => set({ activeTab }),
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
    applyThemeToDocument(settings.preferences.theme);
    set({ hydrated: true, machine, avatar, chat, bots, extensions, workspace, settings });
  },

  subscribe: async () => {
    const unlisteners = await Promise.all([
      homieBridge.onEvent<MachineSnapshot>(HOMIE_EVENTS.MACHINE_CHANGED, (machine) => {
        set({ machine });
      }),
      homieBridge.onEvent<AvatarIntent>(HOMIE_EVENTS.AVATAR_CHANGED, (avatar) => {
        set({ avatar });
      }),
      homieBridge.onEvent<ChatSnapshot>(HOMIE_EVENTS.CHAT_CHANGED, (chat) => {
        set({ chat });
      }),
      homieBridge.onEvent<BotsSnapshot>(HOMIE_EVENTS.BOT_CHANGED, (bots) => {
        set({ bots });
      }),
      homieBridge.onEvent<ExtensionsSnapshot>(HOMIE_EVENTS.EXTENSION_CHANGED, (extensions) => {
        set({ extensions });
      }),
      homieBridge.onEvent<LocalWorkspaceState>(HOMIE_EVENTS.WORKSPACE_CHANGED, (workspace) => {
        set({ workspace });
      }),
      homieBridge.onEvent<SettingsSnapshot>(HOMIE_EVENTS.SETTINGS_CHANGED, (settings) => {
        applyThemeToDocument(settings.preferences.theme);
        set({ settings });
      }),
    ]);
    return () => {
      for (const unlisten of unlisteners) unlisten();
    };
  },

  updateSettings: async (partial) => {
    const patch: SettingsPatchInput = {
      theme: partial.theme ?? null,
      wakeShortcut: partial.wakeShortcut ?? null,
      petAlwaysOnTop: partial.petAlwaysOnTop ?? null,
      dnd: partial.dnd ?? null,
      launchAtLogin: partial.launchAtLogin ?? null,
    };
    const settings = await homieBridge.updateSettings(patch);
    applyThemeToDocument(settings.preferences.theme);
    const avatar = await homieBridge.getAvatarIntent();
    set({ settings, avatar });
  },

  interactAvatar: async (interaction) => {
    const avatar = await homieBridge.interactAvatar(interaction);
    set({ avatar });
  },
}));
