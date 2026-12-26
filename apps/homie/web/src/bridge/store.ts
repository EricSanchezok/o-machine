import { drawingColors } from '@o-machine/interactive-answers';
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
  newDraftPaths,
  removeUploads,
  replaceUploads,
} from '@/bridge/draftUploads';
import type {
  AttachmentReference,
  AvatarIntent,
  AvatarInteraction,
  BlobUploadItem,
  BotsSnapshot,
  BotThreadSnapshot,
  ChatSnapshot,
  DirectConnectInput,
  ExtensionSignalEvent,
  ExtensionsSnapshot,
  LocalWorkspaceState,
  MachineSnapshot,
  OracleSnapshot,
  PairMachineInput,
  PanelWindowState,
  PetOverlayState,
  PetTrayMode,
  RenameMachineInput,
  SettingsPatchInput,
  SettingsSnapshot,
  ThemeMode,
  WorkspaceConfigureInput,
} from '@/bridge/generated';
import { activePairingKey, sameSession } from '@/bridge/machineScope';
import {
  type HomieSurfaceKind,
  type SessionActions,
  type SessionState,
  sessionActions,
} from '@/bridge/sessionActions';
import { clearAttachmentSession } from '@/design/attachmentPreview';
import { resolveSkinId } from '@/design/skins';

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

interface HomieStoreState extends SessionState, SessionActions {
  hydrated: boolean;
  panelFrontmost: boolean;
  petOverlay: PetOverlayState;
  activeTab: PanelTabId;
  extensionNamespaces: Partial<Record<PanelTabId, string>>;
  previousTab: PanelTabId;
  commandOpen: boolean;
  hasUnreadSignal: boolean;
  avatar: AvatarIntent;
  botsHydrated: boolean;
  workspace: LocalWorkspaceState;
  settings: SettingsSnapshot;

  setActiveTab: (tab: PanelTabId, namespace?: string) => void;
  exitBotsWorkspace: () => void;
  setCommandOpen: (open: boolean) => void;
  hydrate: (surface: HomieSurfaceKind, signal: AbortSignal) => Promise<void>;
  subscribe: (surface?: HomieSurfaceKind) => Promise<() => void>;

  pairMachine: (input: PairMachineInput) => Promise<MachineSnapshot>;
  connectDirect: (input: DirectConnectInput) => Promise<MachineSnapshot>;
  selectMachine: (name: string) => Promise<MachineSnapshot>;
  renameMachine: (input: RenameMachineInput) => Promise<MachineSnapshot>;
  removeMachine: (name: string) => Promise<MachineSnapshot>;
  reconnectMachine: () => Promise<MachineSnapshot>;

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
  const switchedHost = activePairingKey(prev.machine) !== activePairingKey(machine);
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
      chat: DEFAULT_CHAT,
      bots: DEFAULT_BOTS,
      extensions: DEFAULT_EXTENSIONS,
      extensionNamespaces: {},
      hasUnreadSignal: false,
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

export const selectBots = (state: HomieStoreState) => state.bots.bots;
export const selectExtensions = (state: HomieStoreState) => state.extensions.extensions;
export const selectActiveMachineName = (state: HomieStoreState) => state.machine.activeMachine;

export const useHomieStore = create<HomieStoreState>((set, get) => ({
  surface: 'panel',
  hydrated: false,
  panelFrontmost: false,
  petOverlay: DEFAULT_PET_OVERLAY,
  activeTab: 'chat',
  extensionNamespaces: {},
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

  setActiveTab: (activeTab, namespace) =>
    set((prev) => ({
      activeTab,
      extensionNamespaces:
        namespace && activeTab.startsWith('ext:')
          ? { ...prev.extensionNamespaces, [activeTab]: namespace }
          : prev.extensionNamespaces,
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

  hydrate: async (surface, signal) => {
    const initial = get();
    if (surface === 'pet' || surface === 'pet-bubble') {
      const [avatar, settings, petOverlay] = await Promise.all([
        homieBridge.getAvatarSnapshot(),
        homieBridge.getSettingsSnapshot(),
        homieBridge.getPetOverlayState(),
      ]);
      if (signal.aborted) return;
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
      if (signal.aborted) return;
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
    if (signal.aborted) return;
    const live = get();
    if (initial.machine !== live.machine && !sameSession(machine, live.machine)) {
      throw new Error('Machine changed during startup');
    }
    applyAppearanceToDocument(settings.preferences.theme, settings.preferences.panelSkin);
    set({
      surface,
      hydrated: true,
      panelFrontmost: panelState.open,
      machine: initial.machine === live.machine ? machine : live.machine,
      avatar: initial.avatar === live.avatar ? avatar : live.avatar,
      chat: initial.chat === live.chat ? chat : live.chat,
      bots: initial.bots === live.bots ? bots : live.bots,
      botsHydrated: live.botsHydrated || bots.bots.length > 0 || machine.connection !== 'connected',
      extensions: initial.extensions === live.extensions ? extensions : live.extensions,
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
            selectBots(get())
              .filter((bot) => bot.status === 'failed')
              .map((bot) => bot.id),
          );
          const newlyFailed = bots.bots.find(
            (bot) => bot.status === 'failed' && !prevFailedIds.has(bot.id),
          );
          if (get().hydrated && newlyFailed && !get().settings.preferences.dnd) {
            void homieBridge.notifyIfHidden(newlyFailed.name, '任务未能完成，请在分身对话中查看。');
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

  ...sessionActions(get, set),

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
