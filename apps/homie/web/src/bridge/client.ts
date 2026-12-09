import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  type AvatarIntent,
  type AvatarInteraction,
  type BotsSnapshot,
  type ChatSnapshot,
  type ExtensionsSnapshot,
  HOMIE_COMMANDS,
  HOMIE_EVENTS,
  type HomieEventName,
  type LocalWorkspaceToggleInput,
  type PairInput,
  type SendMessageInput,
  type SettingsSnapshot,
  type SettingsUpdateInput,
} from '@/bridge/generated';

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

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
      role: 'assistant',
      parts: [
        {
          type: 'text',
          text: 'Hello! I am **Homie** (`apps/homie` Phase 0 scaffold).\n\n- Streaming Markdown is powered by **Streamdown**.\n- Press `Cmd+K` / `Ctrl+K` to open the quick command palette.\n- Switch Light / Dark theme in **Settings** to verify zero visual drift.',
        },
      ],
      timestampMs: 0,
      pending: false,
    },
  ],
  stream: { active: false, reasoningText: '', textPreview: '' },
  hasMoreHistory: false,
};

const DEFAULT_BOTS: BotsSnapshot = {
  bots: [],
  runningCount: 0,
};

const DEFAULT_EXTENSIONS: ExtensionsSnapshot = {
  localWorkspace: {
    enabled: false,
    status: 'disabled',
    extensionId: null,
    rootDir: null,
    lastError: null,
  },
  remoteExtensions: [],
};

let browserSettings: SettingsSnapshot = {
  preferences: {
    theme: 'system',
    wakeShortcut: 'Alt+Space',
    petAlwaysOnTop: true,
    dnd: false,
    launchAtLogin: false,
  },
  machines: [],
  dataDir: '~/.o-machine-homie',
};

export const homieBridge = {
  async getAvatarIntent(): Promise<AvatarIntent> {
    if (!isTauriRuntime()) {
      return {
        ...DEFAULT_AVATAR,
        dnd: browserSettings.preferences.dnd,
        phase: browserSettings.preferences.dnd ? 'sleepy' : 'idle',
      };
    }
    return invoke<AvatarIntent>(HOMIE_COMMANDS.AVATAR_GET_INTENT);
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

  async getChatSnapshot(): Promise<ChatSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_CHAT;
    return invoke<ChatSnapshot>(HOMIE_COMMANDS.CHAT_GET_SNAPSHOT);
  },

  async sendMessage(input: SendMessageInput): Promise<void> {
    if (!isTauriRuntime()) {
      throw new Error('Messaging connects to oms in Phase 1 (scaffold preview mode).');
    }
    await invoke<void>(HOMIE_COMMANDS.CHAT_SEND_MESSAGE, { input });
  },

  async cancelTurn(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.CHAT_CANCEL_TURN);
  },

  async getBotsSnapshot(): Promise<BotsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_BOTS;
    return invoke<BotsSnapshot>(HOMIE_COMMANDS.BOTS_GET_SNAPSHOT);
  },

  async cancelBot(botId: string): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.BOTS_CANCEL, { botId });
  },

  async getExtensionsSnapshot(): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) return DEFAULT_EXTENSIONS;
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.EXTENSIONS_GET_SNAPSHOT);
  },

  async setLocalWorkspaceEnabled(input: LocalWorkspaceToggleInput): Promise<ExtensionsSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('Bundled oms-ext-workspace sidecar supervision lands in Phase 2.');
    }
    return invoke<ExtensionsSnapshot>(HOMIE_COMMANDS.WORKSPACE_SET_ENABLED, { input });
  },

  async getSettingsSnapshot(): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) return browserSettings;
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_GET_SNAPSHOT);
  },

  async updateSettings(patch: SettingsUpdateInput): Promise<SettingsSnapshot> {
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
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.SETTINGS_UPDATE, { patch });
  },

  async pairMachine(input: PairInput): Promise<SettingsSnapshot> {
    if (!isTauriRuntime()) {
      throw new Error('Server pairing lands in Phase 1 (scaffold preview mode).');
    }
    return invoke<SettingsSnapshot>(HOMIE_COMMANDS.PAIR_MACHINE, { input });
  },

  async openPanel(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_OPEN_PANEL);
  },

  async hidePanel(): Promise<void> {
    if (!isTauriRuntime()) return;
    await invoke<void>(HOMIE_COMMANDS.WINDOW_HIDE_PANEL);
  },

  async onEvent<T>(event: HomieEventName, handler: (payload: T) => void): Promise<UnlistenFn> {
    if (!isTauriRuntime()) {
      return () => {};
    }
    return listen<T>(event, (ev) => handler(ev.payload));
  },
};

export { HOMIE_EVENTS };
