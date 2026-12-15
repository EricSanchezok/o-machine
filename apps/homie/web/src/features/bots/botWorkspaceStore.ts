import { create } from 'zustand';
import type {
  BotCapabilityGroupItem,
  BotProjectRef,
  BotSummary,
  OracleReasoningEffort,
} from '@/bridge/generated';
import { type WorkspaceProject, workspaceProjectKey } from '@/features/workspace/projects';

export type BotWorkspaceMode = 'bot' | 'draft';
export type BotSidebarView = 'active' | 'archived';

export interface BotProjectGroup {
  project: WorkspaceProject;
  bots: BotSummary[];
}

export interface GeneralBotItem {
  bot: BotSummary;
  offlineProject: BotProjectRef | null;
}

const DRAFT_STORAGE_KEY = 'homie.bot.drafts.v1';
const MAX_PERSISTED_DRAFTS = 40;
const MAX_DRAFT_CHARS = 32_768;

/**
 * Shared persisted draft key for any un-sent new-Bot draft on `machine` so switching between
 * unbound (`通用`) and project-bound drafts never drops typed text.
 */
export function newBotDraftKey(machine: string | null): string {
  return `${machine ?? 'local'}::__new__`;
}

/**
 * Per-Bot persisted draft key for unsent follow-up messages inside an existing Bot thread.
 */
export function botDraftKey(machine: string | null, botId: string): string {
  return `${machine ?? 'local'}::${botId}`;
}

function loadPersistedDraftTexts(): Record<string, string> {
  if (typeof window === 'undefined') return {};
  try {
    const raw = window.localStorage.getItem(DRAFT_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === 'string' && v.length > 0) {
        out[k] = v.slice(0, MAX_DRAFT_CHARS);
      }
    }
    return out;
  } catch {
    return {};
  }
}

function persistDraftTexts(texts: Record<string, string>): void {
  if (typeof window === 'undefined') return;
  try {
    const entries = Object.entries(texts)
      .filter(([, value]) => value.length > 0)
      .slice(-MAX_PERSISTED_DRAFTS);
    if (entries.length === 0) {
      window.localStorage.removeItem(DRAFT_STORAGE_KEY);
    } else {
      window.localStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(Object.fromEntries(entries)));
    }
  } catch {
    // Ignore storage quota or private browsing write failures.
  }
}

/**
 * Pure deterministic projection grouping active Bots under their online `workspace@1.0`
 * projects while surfacing unbound Bots and offline-project Bots cleanly under「通用」so zero
 * Bots ever vanish when a node disconnects.
 */
export function groupBotsByProject(
  bots: readonly BotSummary[],
  projects: readonly WorkspaceProject[],
): {
  projectGroups: BotProjectGroup[];
  generalBots: GeneralBotItem[];
} {
  const byKey = new Map<string, BotSummary[]>();
  for (const project of projects) {
    byKey.set(workspaceProjectKey(project.node, project.workspaceId), []);
  }

  const generalBots: GeneralBotItem[] = [];
  for (const bot of bots) {
    if (bot.project) {
      const key = workspaceProjectKey(bot.project.node, bot.project.workspaceId);
      const bucket = byKey.get(key);
      if (bucket) {
        bucket.push(bot);
      } else {
        generalBots.push({ bot, offlineProject: bot.project });
      }
    } else {
      generalBots.push({ bot, offlineProject: null });
    }
  }

  const projectGroups: BotProjectGroup[] = projects.map((project) => ({
    project,
    bots: byKey.get(workspaceProjectKey(project.node, project.workspaceId)) ?? [],
  }));

  return { projectGroups, generalBots };
}

interface BotWorkspaceStoreState {
  mode: BotWorkspaceMode;
  selectedBotId: string | null;
  lastSelectedBotId: string | null;
  draftProject: BotProjectRef | null;
  draftModel: string | null;
  draftReasoningEffort: OracleReasoningEffort | null;
  draftFocusSeq: number;
  draftTexts: Record<string, string>;
  draftUploadIds: Record<string, string[]>;
  sidebarView: BotSidebarView;
  searchQuery: string;
  configSheetOpen: boolean;
  projectDialogOpen: boolean;
  projectDialogRemoteOnly: boolean;
  editingProject: WorkspaceProject | null;
  capabilityGroups: BotCapabilityGroupItem[];
  capabilityGroupsLoaded: boolean;

  selectBot: (botId: string) => void;
  startDraft: (project?: BotProjectRef | null) => void;
  setDraftProject: (project: BotProjectRef | null) => void;
  setDraftModel: (model: string | null) => void;
  setDraftReasoningEffort: (effort: OracleReasoningEffort | null) => void;
  setDraftText: (key: string, text: string) => void;
  setDraftUploadIds: (key: string, uploadIds: string[]) => void;
  clearDraft: (key: string) => void;
  reconcileOnTabExit: (machine: string | null) => void;
  openArchivedView: (keepQuery?: boolean) => void;
  closeArchivedView: () => void;
  setSearchQuery: (query: string) => void;
  setConfigSheetOpen: (open: boolean) => void;
  openProjectDialog: (
    editing?: WorkspaceProject | null,
    options?: { remoteOnly?: boolean },
  ) => void;
  closeProjectDialog: () => void;
  setCapabilityGroups: (groups: BotCapabilityGroupItem[]) => void;
  resetForMachineSwitch: () => void;
}

export const useBotWorkspaceStore = create<BotWorkspaceStoreState>((set) => ({
  mode: 'bot',
  selectedBotId: null,
  lastSelectedBotId: null,
  draftProject: null,
  draftModel: null,
  draftReasoningEffort: null,
  draftFocusSeq: 0,
  draftTexts: loadPersistedDraftTexts(),
  draftUploadIds: {},
  sidebarView: 'active',
  searchQuery: '',
  configSheetOpen: false,
  projectDialogOpen: false,
  projectDialogRemoteOnly: false,
  editingProject: null,
  capabilityGroups: [],
  capabilityGroupsLoaded: false,

  selectBot: (botId) =>
    set({
      mode: 'bot',
      selectedBotId: botId,
      lastSelectedBotId: botId,
      configSheetOpen: false,
    }),

  startDraft: (project = null) =>
    set((state) => ({
      mode: 'draft',
      selectedBotId: null,
      draftProject: project,
      draftFocusSeq: state.draftFocusSeq + 1,
      configSheetOpen: false,
    })),

  setDraftProject: (draftProject) => set({ draftProject }),
  setDraftModel: (draftModel) => set({ draftModel }),
  setDraftReasoningEffort: (draftReasoningEffort) => set({ draftReasoningEffort }),

  setDraftText: (key, text) =>
    set((state) => {
      const bounded = text.slice(0, MAX_DRAFT_CHARS);
      const next = { ...state.draftTexts };
      if (bounded.length > 0) {
        next[key] = bounded;
      } else {
        delete next[key];
      }
      persistDraftTexts(next);
      return { draftTexts: next };
    }),

  setDraftUploadIds: (key, uploadIds) =>
    set((state) => {
      const next = { ...state.draftUploadIds };
      if (uploadIds.length > 0) {
        next[key] = uploadIds;
      } else {
        delete next[key];
      }
      return { draftUploadIds: next };
    }),

  clearDraft: (key) =>
    set((state) => {
      const nextTexts = { ...state.draftTexts };
      delete nextTexts[key];
      persistDraftTexts(nextTexts);
      const nextUploads = { ...state.draftUploadIds };
      delete nextUploads[key];
      return { draftTexts: nextTexts, draftUploadIds: nextUploads };
    }),

  reconcileOnTabExit: (machine) =>
    set((state) => {
      if (state.mode !== 'draft') return state;
      const key = newBotDraftKey(machine);
      const hasText = Boolean(state.draftTexts[key]?.trim());
      const hasAttachments = (state.draftUploadIds[key]?.length ?? 0) > 0;
      if (hasText || hasAttachments) {
        return state;
      }
      return {
        mode: 'bot',
        selectedBotId: state.lastSelectedBotId,
        draftProject: null,
      };
    }),

  openArchivedView: (keepQuery = false) =>
    set((state) => ({
      sidebarView: 'archived',
      searchQuery: keepQuery ? state.searchQuery : '',
    })),

  closeArchivedView: () =>
    set({
      sidebarView: 'active',
      searchQuery: '',
    }),

  setSearchQuery: (searchQuery) => set({ searchQuery }),
  setConfigSheetOpen: (configSheetOpen) => set({ configSheetOpen }),

  openProjectDialog: (editing = null, options) =>
    set({
      projectDialogOpen: true,
      projectDialogRemoteOnly: Boolean(options?.remoteOnly && !editing),
      editingProject: editing,
    }),

  closeProjectDialog: () =>
    set({
      projectDialogOpen: false,
      projectDialogRemoteOnly: false,
      editingProject: null,
    }),

  setCapabilityGroups: (capabilityGroups) =>
    set({ capabilityGroups, capabilityGroupsLoaded: true }),

  resetForMachineSwitch: () =>
    set({
      mode: 'bot',
      selectedBotId: null,
      lastSelectedBotId: null,
      draftProject: null,
      draftModel: null,
      draftReasoningEffort: null,
      draftUploadIds: {},
      sidebarView: 'active',
      searchQuery: '',
      configSheetOpen: false,
      projectDialogOpen: false,
      projectDialogRemoteOnly: false,
      editingProject: null,
      capabilityGroups: [],
      capabilityGroupsLoaded: false,
    }),
}));
