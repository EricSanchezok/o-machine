import type {
  AvatarIntent,
  BotsSnapshot,
  ChatSnapshot,
  ExtensionsSnapshot,
  LocalWorkspaceState,
  MachineSnapshot,
  OracleSnapshot,
  PetOverlayState,
  SettingsSnapshot,
  TelemetryOverview,
} from '@/bridge/generated';
import { DEFAULT_SKIN_ID } from '@/design/skins';

export const DEFAULT_MACHINE: MachineSnapshot = {
  connection: 'unpaired',
  transport: null,
  activeMachine: null,
  machines: [],
  lastError: null,
};

export const DEFAULT_AVATAR: AvatarIntent = {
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
  chatActivity: {
    activeCount: 0,
    kind: 'idle',
    lastError: null,
  },
};

export const DEFAULT_CHAT: ChatSnapshot = {
  messages: [],
  activity: {
    activeCount: 0,
    kind: 'idle',
    lastError: null,
  },
  hasMoreHistory: false,
  oldestEventId: null,
};

export const DEFAULT_BOTS: BotsSnapshot = {
  bots: [],
  runningCount: 0,
};

export const DEFAULT_EXTENSIONS: ExtensionsSnapshot = {
  extensions: [],
  controlServices: [],
  declaredSignals: [],
  recentSignals: [],
};

export const DEFAULT_WORKSPACE: LocalWorkspaceState = {
  enabled: false,
  status: 'disabled',
  extensionId: null,
  rootDir: null,
  lastError: null,
};

export const DEFAULT_TELEMETRY_OVERVIEW: TelemetryOverview = {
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

export const DEFAULT_ORACLE: OracleSnapshot = {
  defaults: {
    defaultModel: '',
    defaultReasoningEffort: null,
    botModel: null,
    botReasoningEffort: null,
    utilityModel: null,
    utilityReasoningEffort: null,
    arbiterModel: null,
    arbiterReasoningEffort: null,
  },
  providers: [],
  routes: [],
  models: [],
};

export const DEFAULT_SETTINGS: SettingsSnapshot = {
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
    downloadDir: null,
  },
  dataDir: '~/.o-machine-homie',
  resolvedDownloadDir: '~/Downloads',
  logsDir: '~/.o-machine-homie/logs',
};

export const DEFAULT_PET_OVERLAY: PetOverlayState = {
  tray: 'closed',
  trayPlacement: 'below',
  bubblePlacement: 'above',
  bubbleFolded: false,
  bubbleVisible: false,
  stagedUploadIds: [],
  trayAnchorXPt: 156,
  bubbleAnchorXPt: 174,
  bubbleAnchorYPt: 154,
  trayAlign: 'center',
  bubbleAlign: 'center',
};
