import { drawingColors } from '@o-machine/interactive-answers';
import { useEffect } from 'react';
import { create } from 'zustand';
import { HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import {
  DEFAULT_AVATAR,
  DEFAULT_BOTS,
  DEFAULT_CHAT,
  DEFAULT_EXTENSIONS,
  DEFAULT_MACHINE,
  DEFAULT_ORACLE,
  DEFAULT_PET_OVERLAY,
  DEFAULT_SETTINGS,
  DEFAULT_WORKSPACE,
} from '@/bridge/defaults';
import {
  addDraftUploads,
  CHAT_DRAFT,
  type DraftUploads,
  newDraftPaths,
  removeUploads,
  replaceUploads,
} from '@/bridge/draftUploads';
import type {
  AttachmentReference,
  AvatarIntent,
  AvatarInteraction,
  BlobUploadItem,
  BotHistoryInput,
  BotPatchInput,
  BotSpawnInput,
  BotsSnapshot,
  BotTalkInput,
  BotThreadSnapshot,
  ChatHistoryInput,
  ChatSnapshot,
  DirectConnectInput,
  ExtensionSignalEvent,
  ExtensionsSnapshot,
  ExtensionToggleInput,
  LocalWorkspaceState,
  MachineSnapshot,
  OracleSnapshot,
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
import { clearAttachmentSession } from '@/design/attachmentPreview';
import { resolveSkinId } from '@/design/skins';

export type HomieSurfaceKind = 'panel' | 'pet' | 'pet-tray' | 'pet-bubble';

export type PanelTabId =
  | 'chat'
  | 'bots'
  | 'overview'
  | 'extensions'
  | 'machines'
  | 'models'
  | 'settings'
  | `ext:${string}`;

const MAX_RECENT_EXTENSION_SIGNALS = 64;

interface HomieStoreState extends DraftUploads {
  surface: HomieSurfaceKind;
  hydrated: boolean;
  panelFrontmost: boolean;
  petOverlay: PetOverlayState;
  activeTab: PanelTabId;
  previousTab: PanelTabId;
  commandOpen: boolean;
  hasUnreadSignal: boolean;
  machine: MachineSnapshot;
  avatar: AvatarIntent;
  chat: ChatSnapshot;
  bots: BotsSnapshot;
  botsHydrated: boolean;
  botThread: BotThreadSnapshot | null;
  oracle: OracleSnapshot;
  extensions: ExtensionsSnapshot;
  workspace: LocalWorkspaceState;
  settings: SettingsSnapshot;

  setActiveTab: (tab: PanelTabId) => void;
  exitBotsWorkspace: () => void;
  setCommandOpen: (open: boolean) => void;
  hydrate: (surface?: HomieSurfaceKind) => Promise<void>;
  subscribe: (surface?: HomieSurfaceKind) => Promise<() => void>;

  pairMachine: (input: PairMachineInput) => Promise<MachineSnapshot>;
  connectDirect: (input: DirectConnectInput) => Promise<MachineSnapshot>;
  selectMachine: (name: string) => Promise<MachineSnapshot>;
  renameMachine: (input: RenameMachineInput) => Promise<MachineSnapshot>;
  removeMachine: (name: string) => Promise<MachineSnapshot>;
  reconnectMachine: () => Promise<MachineSnapshot>;

  sendMessage: (input: SendMessageInput) => Promise<ChatSnapshot>;
  cancelTurn: (turnId?: number | null) => Promise<void>;
  loadHistory: (input: ChatHistoryInput) => Promise<ChatSnapshot>;

  openBot: (botId: string | null) => Promise<BotThreadSnapshot | null>;
  loadBotHistory: (input: BotHistoryInput) => Promise<BotThreadSnapshot>;
  spawnBot: (input: BotSpawnInput) => Promise<BotThreadSnapshot>;
  talkBot: (input: BotTalkInput) => Promise<BotsSnapshot>;
  patchBot: (input: BotPatchInput) => Promise<BotThreadSnapshot>;
  summarizeBotProfile: (botId: string) => Promise<BotThreadSnapshot>;
  stopBot: (botId: string) => Promise<BotsSnapshot>;
  closeBot: (botId: string) => Promise<BotsSnapshot>;

  refreshOracle: () => Promise<OracleSnapshot>;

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
  pickPetFiles: () => Promise<PetOverlayState>;
  clearPetAttachments: (uploadId?: string) => Promise<PetOverlayState>;
  setPetBubbleFolded: (folded: boolean) => Promise<PetOverlayState>;

  attachToChat: (reference: AttachmentReference, signal: AbortSignal) => Promise<boolean>;
  stageDraftFiles: (draft: string, droppedPaths?: string[]) => Promise<void>;
  cancelBlobUpload: (uploadId: string) => Promise<void>;
  retryBlobUpload: (uploadId: string) => Promise<void>;
}

let activeThemeMode: ThemeMode = 'system';
let systemColorSchemeMedia: MediaQueryList | null = null;

function resolveEffectiveTheme(theme: ThemeMode): 'light' | 'dark' {
  if (theme === 'light' || theme === 'dark') return theme;
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
  return 'light';
}

function applyTheme(theme: ThemeMode) {
  const effective = resolveEffectiveTheme(theme);
  const root = document.documentElement;
  root.setAttribute('data-theme', effective);
  for (const [name, value] of Object.entries(drawingColors[effective])) {
    root.style.setProperty(`--figure-${name}`, value);
  }
}

function handleSystemColorSchemeChange(): void {
  if (activeThemeMode === 'system' && typeof document !== 'undefined') {
    applyTheme('system');
  }
}

function applyAppearanceToDocument(theme: ThemeMode, panelSkin: string): void {
  activeThemeMode = theme;
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    if (!systemColorSchemeMedia) {
      systemColorSchemeMedia = window.matchMedia('(prefers-color-scheme: dark)');
      systemColorSchemeMedia.addEventListener('change', handleSystemColorSchemeChange);
    }
  }
  if (typeof document !== 'undefined') {
    applyTheme(theme);
    document.documentElement.setAttribute('data-skin', resolveSkinId(panelSkin));
  }
}

function applyMachineUpdate(
  prev: HomieStoreState,
  machine: MachineSnapshot,
): Partial<HomieStoreState> {
  const switchedHost =
    prev.machine.activeMachine !== null && prev.machine.activeMachine !== machine.activeMachine;
  if (
    switchedHost ||
    prev.machine.session !== machine.session ||
    (prev.machine.connection === 'connected' && machine.connection !== 'connected')
  ) {
    clearAttachmentSession();
  }
  if (switchedHost) {
    return {
      machine,
      botsHydrated: false,
      botThread: null,
      oracle: DEFAULT_ORACLE,
      blobUploads: {},
      draftUploadIds: {},
      activeTab: prev.activeTab.startsWith('ext:') ? 'chat' : prev.activeTab,
    };
  }
  return { machine };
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

  const chatActivity =
    prev.chatActivity.activeCount === next.chatActivity.activeCount &&
    prev.chatActivity.kind === next.chatActivity.kind &&
    prev.chatActivity.lastError === next.chatActivity.lastError
      ? prev.chatActivity
      : next.chatActivity;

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
    activeBots === prev.activeBots &&
    chatActivity === prev.chatActivity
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
    chatActivity,
  };
}

function appendExtensionSignal(
  prev: ExtensionsSnapshot,
  incoming: ExtensionSignalEvent,
): ExtensionsSnapshot {
  if (prev.recentSignals.some((sig) => sig.id === incoming.id)) {
    return prev;
  }
  const nextSignals =
    prev.recentSignals.length >= MAX_RECENT_EXTENSION_SIGNALS
      ? [
          ...prev.recentSignals.slice(prev.recentSignals.length - MAX_RECENT_EXTENSION_SIGNALS + 1),
          incoming,
        ]
      : [...prev.recentSignals, incoming];
  return {
    ...prev,
    recentSignals: nextSignals,
  };
}

export const useHomieStore = create<HomieStoreState>((set, get) => ({
  surface: 'panel',
  hydrated: false,
  panelFrontmost: false,
  petOverlay: DEFAULT_PET_OVERLAY,
  activeTab: 'chat',
  previousTab: 'chat',
  commandOpen: false,
  hasUnreadSignal: false,
  machine: DEFAULT_MACHINE,
  avatar: DEFAULT_AVATAR,
  chat: DEFAULT_CHAT,
  bots: DEFAULT_BOTS,
  botsHydrated: false,
  botThread: null,
  oracle: DEFAULT_ORACLE,
  extensions: DEFAULT_EXTENSIONS,
  workspace: DEFAULT_WORKSPACE,
  settings: DEFAULT_SETTINGS,
  blobUploads: {},
  draftUploadIds: {},

  setActiveTab: (activeTab) =>
    set((prev) => ({
      activeTab,
      previousTab:
        activeTab === 'bots' && prev.activeTab !== 'bots' ? prev.activeTab : prev.previousTab,
      hasUnreadSignal:
        activeTab === 'extensions' || activeTab.startsWith('ext:') ? false : prev.hasUnreadSignal,
    })),

  exitBotsWorkspace: () =>
    set((prev) => ({
      activeTab: prev.previousTab === 'bots' ? 'chat' : prev.previousTab,
    })),

  setCommandOpen: (commandOpen) => set({ commandOpen }),

  hydrate: async (surface = 'panel') => {
    if (surface === 'pet' || surface === 'pet-bubble') {
      const [avatar, settings, petOverlay] = await Promise.all([
        homieBridge.getAvatarSnapshot(),
        homieBridge.getSettingsSnapshot(),
        homieBridge.getPetOverlayState(),
      ]);
      applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
      set({
        surface,
        hydrated: true,
        avatar,
        settings,
        petOverlay,
      });
      return;
    }

    if (surface === 'pet-tray') {
      const [avatar, settings, petOverlay, panelState, uploads] = await Promise.all([
        homieBridge.getAvatarSnapshot(),
        homieBridge.getSettingsSnapshot(),
        homieBridge.getPetOverlayState(),
        homieBridge.getPanelWindowState(),
        homieBridge.getBlobUploadSnapshot(),
      ]);
      applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
      set({
        surface,
        hydrated: true,
        avatar,
        settings,
        petOverlay,
        panelFrontmost: panelState.open,
        ...replaceUploads(get(), uploads),
      });
      return;
    }

    const [machine, avatar, chat, bots, extensions, workspace, settings, panelState, uploads] =
      await Promise.all([
        homieBridge.getMachineSnapshot(),
        homieBridge.getAvatarSnapshot(),
        homieBridge.getChatSnapshot(),
        homieBridge.getBotsSnapshot(),
        homieBridge.getExtensionsSnapshot(),
        homieBridge.getWorkspaceSnapshot(),
        homieBridge.getSettingsSnapshot(),
        homieBridge.getPanelWindowState(),
        homieBridge.getBlobUploadSnapshot(),
      ]);
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
    set({
      surface,
      hydrated: true,
      panelFrontmost: panelState.open,
      machine,
      avatar,
      chat,
      bots,
      botsHydrated: bots.bots.length > 0 || machine.connection !== 'connected',
      extensions,
      workspace,
      settings,
      ...replaceUploads(get(), uploads),
    });
  },

  subscribe: async (surface = 'panel') => {
    set({ surface });
    const listenerPromises: Array<Promise<() => void>> = [
      homieBridge.onEvent<AvatarIntent>(HOMIE_EVENTS.AVATAR_CHANGED, (avatar) => {
        if (surface === 'panel' && get().hydrated) {
          const prevTopId = get().avatar.bubbles[0]?.id;
          const nextTop = avatar.bubbles[0];
          if (nextTop && nextTop.id !== prevTopId && !avatar.dnd) {
            void homieBridge.notifyIfHidden('Homie', nextTop.text);
          }
        }
        set((prev) => ({ avatar: stabilizeAvatarIntent(prev.avatar, avatar) }));
      }),
      homieBridge.onEvent<SettingsSnapshot>(HOMIE_EVENTS.SETTINGS_CHANGED, (settings) => {
        applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
        set({ settings });
      }),
    ];

    if (surface === 'pet' || surface === 'pet-tray' || surface === 'pet-bubble') {
      listenerPromises.push(
        homieBridge.onEvent<PetOverlayState>(HOMIE_EVENTS.WINDOW_PET_OVERLAY, (petOverlay) => {
          set({ petOverlay });
        }),
      );
    }

    if (surface === 'panel' || surface === 'pet-tray') {
      listenerPromises.push(
        homieBridge.onEvent<PanelWindowState>(HOMIE_EVENTS.WINDOW_PANEL_STATE, (state) => {
          set({ panelFrontmost: state.open });
        }),
        homieBridge.onEvent<BlobUploadItem[]>(HOMIE_EVENTS.BLOB_UPLOADS_CHANGED, (uploads) => {
          set((prev) => replaceUploads(prev, uploads));
        }),
      );
    }

    if (surface === 'panel') {
      listenerPromises.push(
        homieBridge.onEvent<MachineSnapshot>(HOMIE_EVENTS.MACHINE_CHANGED, (machine) => {
          set((prev) => applyMachineUpdate(prev, machine));
        }),
        homieBridge.onEvent<ChatSnapshot>(HOMIE_EVENTS.CHAT_CHANGED, (chat) => {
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
          if (get().hydrated && newlyFailed && !get().settings.preferences.dnd) {
            void homieBridge.notifyIfHidden(
              newlyFailed.name,
              newlyFailed.statusNote ?? '任务执行异常',
            );
          }
          set({ bots, botsHydrated: true });
        }),
        homieBridge.onEvent<BotThreadSnapshot | null>(
          HOMIE_EVENTS.BOT_THREAD_CHANGED,
          (botThread) => {
            set({ botThread });
          },
        ),
        homieBridge.onEvent<OracleSnapshot>(HOMIE_EVENTS.ORACLE_CHANGED, (oracle) => {
          set({ oracle });
        }),
        homieBridge.onEvent<ExtensionsSnapshot>(HOMIE_EVENTS.EXTENSION_CHANGED, (extensions) => {
          set({ extensions });
        }),
        homieBridge.onEvent<ExtensionSignalEvent>(HOMIE_EVENTS.EXTENSION_SIGNAL, (signal) => {
          set((prev) => {
            const cur = prev.activeTab;
            const markUnread = cur !== 'extensions' && !cur.startsWith('ext:');
            return {
              extensions: appendExtensionSignal(prev.extensions, signal),
              hasUnreadSignal: markUnread ? true : prev.hasUnreadSignal,
            };
          });
        }),
        homieBridge.onEvent<LocalWorkspaceState>(HOMIE_EVENTS.WORKSPACE_CHANGED, (workspace) => {
          set({ workspace });
        }),
      );
    }

    const settled = await Promise.allSettled(listenerPromises);
    const unlisteners: Array<() => void> = [];
    let firstError: unknown;
    for (const res of settled) {
      if (res.status === 'fulfilled') {
        unlisteners.push(res.value);
      } else if (firstError === undefined) {
        firstError = res.reason;
      }
    }
    if (firstError !== undefined) {
      for (const unlisten of unlisteners) unlisten();
      throw firstError;
    }
    return () => {
      for (const unlisten of unlisteners) unlisten();
    };
  },

  pairMachine: async (input) => {
    const machine = await homieBridge.pairMachine(input);
    set((prev) => applyMachineUpdate(prev, machine));
    return machine;
  },

  connectDirect: async (input) => {
    const machine = await homieBridge.connectDirect(input);
    set((prev) => applyMachineUpdate(prev, machine));
    return machine;
  },

  selectMachine: async (name) => {
    const machine = await homieBridge.selectMachine(name);
    set((prev) => applyMachineUpdate(prev, machine));
    return machine;
  },

  renameMachine: async (input) => {
    const machine = await homieBridge.renameMachine(input);
    set({ machine });
    return machine;
  },

  removeMachine: async (name) => {
    const machine = await homieBridge.removeMachine(name);
    set((prev) => applyMachineUpdate(prev, machine));
    return machine;
  },

  reconnectMachine: async () => {
    const machine = await homieBridge.reconnectMachine();
    set((prev) => applyMachineUpdate(prev, machine));
    return machine;
  },

  sendMessage: async (input) => {
    const chat = await homieBridge.sendMessage(input);
    if (input.uploadIds.length) set((prev) => removeUploads(prev, input.uploadIds));
    if (get().surface === 'panel') {
      set((prev) => {
        const prevMaxId = prev.chat.messages.reduce((max, m) => Math.max(max, m.eventId ?? 0), 0);
        const nextMaxId = chat.messages.reduce((max, m) => Math.max(max, m.eventId ?? 0), 0);
        if (prevMaxId > nextMaxId || prev.chat.messages.length > chat.messages.length) {
          return prev;
        }
        return { chat };
      });
    }
    return chat;
  },

  cancelTurn: async (turnId) => {
    await homieBridge.cancelTurn(turnId);
  },

  loadHistory: async (input) => {
    const chat = await homieBridge.loadHistory(input);
    set({ chat });
    return chat;
  },

  openBot: async (botId) => {
    const botThread = await homieBridge.openBot(botId);
    // Ignore superseded `null` returns from stale `openBot(nonNull)` races so an already-loaded
    // newer Bot thread is never wiped out.
    if (botId === null || botThread !== null) {
      set({ botThread });
    }
    return botThread;
  },

  loadBotHistory: async (input) => {
    const botThread = await homieBridge.loadBotHistory(input);
    set({ botThread });
    return botThread;
  },

  spawnBot: async (input) => {
    const botThread = await homieBridge.spawnBot(input);
    if (input.uploadIds.length) set((prev) => removeUploads(prev, input.uploadIds));
    set({ botThread });
    return botThread;
  },

  talkBot: async (input) => {
    const bots = await homieBridge.talkBot(input);
    if (input.uploadIds.length) set((prev) => removeUploads(prev, input.uploadIds));
    set({ bots });
    return bots;
  },

  patchBot: async (input) => {
    const botThread = await homieBridge.patchBot(input);
    set({ botThread });
    return botThread;
  },

  summarizeBotProfile: async (botId) => {
    const botThread = await homieBridge.summarizeBotProfile(botId);
    set({ botThread });
    return botThread;
  },

  stopBot: async (botId) => {
    const bots = await homieBridge.stopBot(botId);
    set({ bots });
    return bots;
  },

  closeBot: async (botId) => {
    const bots = await homieBridge.closeBot(botId);
    set({ bots });
    return bots;
  },

  refreshOracle: async () => {
    const oracle = await homieBridge.getOracleSnapshot();
    set({ oracle });
    return oracle;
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
      downloadDir: partial.downloadDir ?? null,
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
    set({ panelFrontmost: next.open });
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

  pickPetFiles: async () => {
    const petOverlay = await homieBridge.pickPetFiles();
    set({ petOverlay });
    return petOverlay;
  },

  clearPetAttachments: async (uploadId) => {
    const petOverlay = await homieBridge.clearPetAttachments(uploadId);
    set({ petOverlay });
    return petOverlay;
  },

  setPetBubbleFolded: async (folded) => {
    const petOverlay = await homieBridge.setPetBubbleFolded(folded);
    set({ petOverlay });
    return petOverlay;
  },

  attachToChat: async (reference, signal) => {
    if (signal.aborted || get().machine.session !== reference.session) return false;
    const file = await homieBridge.stageHistoryAttachment(reference);
    const { machine, blobUploads } = get();
    const current = blobUploads[file.uploadId] ?? file;
    if (
      signal.aborted ||
      machine.session !== reference.session ||
      machine.connection !== 'connected' ||
      current.stage !== 'ready'
    ) {
      await homieBridge.cancelBlobUpload(file.uploadId);
      return false;
    }
    set((prev) => addDraftUploads(prev, CHAT_DRAFT, [current]));
    return true;
  },

  stageDraftFiles: async (draft, droppedPaths) => {
    const { session, activeMachine } = get().machine;
    const paths = droppedPaths ?? (await homieBridge.pickFiles());
    if (!paths.length) return;
    const state = get();
    if (state.machine.session !== session || state.machine.activeMachine !== activeMachine) {
      throw new Error('连接已切换，请重新添加附件');
    }
    const fresh = newDraftPaths(state, draft, paths);
    if (!fresh.length) return;
    const created = await homieBridge.stageBlobUploads({ session, paths: fresh });
    if (!created.length) return;
    const current = get().machine;
    if (current.session !== session || current.activeMachine !== activeMachine) {
      await Promise.all(created.map((item) => homieBridge.cancelBlobUpload(item.uploadId)));
      throw new Error('连接已切换，请重新添加附件');
    }
    set((prev) => addDraftUploads(prev, draft, created));
  },

  cancelBlobUpload: async (uploadId) => {
    await homieBridge.cancelBlobUpload(uploadId);
    set((prev) => removeUploads(prev, [uploadId]));
  },

  retryBlobUpload: async (uploadId) => {
    const original = get().blobUploads[uploadId];
    if (!original) return;
    const updated = await homieBridge.retryBlobUpload(uploadId);
    set((prev) =>
      prev.blobUploads[uploadId] === original
        ? { blobUploads: { ...prev.blobUploads, [uploadId]: updated } }
        : prev,
    );
  },
}));

/**
 * Declarative per-surface store bootstrap: attaches strictly the live event listeners required by
 * `surface` BEFORE hydrating its minimal snapshot slice, keeping Pet satellite WebViews lean and
 * guaranteeing `panel` is the sole OS notification dispatcher.
 */
export function useHomieSurfaceSync(surface: HomieSurfaceKind): void {
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);

  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void subscribe(surface).then((unlisten) => {
      if (disposed) {
        unlisten();
        return;
      }
      cleanup = unlisten;
      void hydrate(surface);
    });
    return () => {
      disposed = true;
      clearAttachmentSession();
      cleanup?.();
    };
  }, [hydrate, subscribe, surface]);
}
