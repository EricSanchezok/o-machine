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
  HOMIE_COMMANDS,
  HOMIE_EVENTS,
  type HomieEventName,
  type LocalWorkspaceState,
  type MachineSnapshot,
  type PairMachineInput,
  type SendMessageInput,
  type SettingsPatchInput,
  type SettingsSnapshot,
  type WorkspaceConfigureInput,
} from '@/bridge/generated';

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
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
  gaze: { dx: 0, dy: 0, isNear: false },
  audioLevel: 0,
  unreadCount: 0,
  dnd: false,
  bubble: null,
};

const DEFAULT_CHAT: ChatSnapshot = {
  messages: [
    {
      id: 'scaffold-welcome',
      eventId: null,
      role: 'assistant',
      parts: [
        {
          type: 'text',
          text: 'Hello! I am **Homie** (`apps/homie`).\n\n- Pair with an O-Machine server in **Pairing** to start chatting.\n- Press `Cmd+K` / `Ctrl+K` to open the quick command palette.\n- Switch Light / Dark theme in **Settings**.',
        },
      ],
      timestampMs: 0,
      pending: false,
      interrupted: false,
    },
  ],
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

let browserSettings: SettingsSnapshot = {
  preferences: {
    theme: 'system',
    wakeShortcut: 'Alt+Space',
    petAlwaysOnTop: true,
    dnd: false,
    launchAtLogin: false,
  },
  dataDir: '~/.o-machine-homie',
};

export const homieBridge = {
  // Domain 1: machine
  async getMachineSnapshot(): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_SNAPSHOT);
  },

  async pairMachine(input: PairMachineInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('Server pairing requires the Tauri desktop runtime.');
    }
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_PAIR, { input });
  },

  async connectDirect(input: DirectConnectInput): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('Direct connection requires the Tauri desktop runtime.');
    }
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_CONNECT_DIRECT, { input });
  },

  async selectMachine(name: string): Promise<MachineSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_MACHINE;
    return invoke<MachineSnapshot>(HOMIE_COMMANDS.MACHINE_SELECT, { name });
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
      throw new Error('Chat transport requires the Tauri desktop runtime.');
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
      throw new Error('Extension Control Plane RPC requires the Tauri desktop runtime.');
    }
    return invoke<ExtensionControlCallOutput>(HOMIE_COMMANDS.EXTENSION_CONTROL_CALL, { input });
  },

  async emitExtensionSignal(input: ExtensionSignalEmitInput): Promise<string> {
    if (!isTauriRuntime()) return '{}';
    return invoke<string>(HOMIE_COMMANDS.EXTENSION_SIGNAL_EMIT, { input });
  },

  // Domain 5: workspace
  async getWorkspaceSnapshot(): Promise<LocalWorkspaceState> {
    if (!isTauriRuntime()) return DEFAULT_WORKSPACE;
    return invoke<LocalWorkspaceState>(HOMIE_COMMANDS.WORKSPACE_SNAPSHOT);
  },

  async configureWorkspace(input: WorkspaceConfigureInput): Promise<LocalWorkspaceState> {
    if (!isTauriRuntime()) {
      throw new Error('Local workspace sidecar requires the Tauri desktop runtime.');
    }
    return invoke<LocalWorkspaceState>(HOMIE_COMMANDS.WORKSPACE_CONFIGURE, { input });
  },

  // Domain 6: avatar
  async getAvatarIntent(): Promise<AvatarIntent> {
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
        phase: browserSettings.preferences.dnd ? 'sleepy' : 'idle',
        mood: interaction.kind === 'pet' ? 'happy' : 'curious',
      };
    }
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_INTERACT, { interaction });
  },

  async dismissAvatarBubble(): Promise<AvatarIntent> {
    if (!isTauriRuntime()) return DEFAULT_AVATAR;
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_DISMISS_BUBBLE);
  },

  // Domain 7: settings
  async getSettingsSnapshot(): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) return browserSettings;
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_SNAPSHOT);
  },

  async updateSettings(patch: SettingsPatchInput): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) {
      browserSettings = {
        ...browserSettings,
        preferences: {
          ...browserSettings.preferences,
          ...(patch.theme !== null ? { theme: patch.theme } : {}),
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
  async openPanel(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_OPEN_PANEL);
  },

  async hidePanel(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_HIDE_PANEL);
  },

  async togglePet(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_TOGGLE_PET);
  },

  async onEvent<T>(event: HomieEventName, handler: (payload: T) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<T>(event, (ev) => handler(ev.payload));
  },
};

export { HOMIE_EVENTS };
